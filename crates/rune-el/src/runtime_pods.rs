//! Pure runtime PODs, validators, thread-local foreground capture state, and titlebar `El`
//! builders shared between `rune-el` and `rune`.

#![forbid(unsafe_code)]

pub mod auth_session;
pub mod frame;
pub mod motion_gate;
pub mod native_view;
pub mod share;
pub mod system_material;
pub mod titlebar;

/// App configuration normalization helpers and pure app PODs.
pub mod app {
    /// Normalizes a wheel-notch scroll distance (window points per line/notch): positive finite
    /// values override the platform default; zero, negative, NaN, and infinite values normalize
    /// to `None` (platform default).
    #[inline]
    pub fn normalize_wheel_line(points: f32) -> Option<f32> {
        (points.is_finite() && points > 0.0).then_some(points)
    }

    /// Normalizes a precise trackpad/touchpad scroll multiplier: positive finite values are kept;
    /// zero, negative, NaN, and infinite values restore the default `1.0`.
    #[inline]
    pub fn normalize_trackpad_scroll_multiplier(multiplier: f32) -> f32 {
        if multiplier.is_finite() && multiplier > 0.0 {
            multiplier
        } else {
            1.0
        }
    }

    /// Normalizes a wake-rate cap (Hz) for `El::reveal` word fades: finite positive values clamp
    /// to at least `1.0` Hz, while zero, negative, NaN and infinite values normalize to `0.0`
    /// (uncapped display rate).
    #[inline]
    pub fn normalize_reveal_fps(fps: f32) -> f32 {
        if fps.is_finite() && fps > 0.0 {
            fps.max(1.0)
        } else {
            0.0
        }
    }

    /// Per-island CPU heap memory estimate (in bytes), excluding shared font collections.
    ///
    /// Values are order-of-magnitude estimates derived from the island's live retained tree, layout
    /// and virtual-list arenas, paint/interaction tables, shaped text caches, and CPU glyph atlas.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct RuntimeMemory {
        /// Retained element tree arenas, node tables, paths, keys, boxes, and deduplicated handlers.
        pub retained_tree_bytes: u64,
        /// Taffy layout storage, commit apply scratch, layout-read tables, and mounted/parked virtuals.
        pub layout_bytes: u64,
        /// Paint instance/mark buffers, paint scratch/keep, hit-test/motion/scroll tables, animation
        /// scene, and CPU image backing pages.
        pub paint_interaction_bytes: u64,
        /// Per-instance shaped text caches, glyph/icon caches, and private font metadata (excluding
        /// shared font collections reported in `SharedIslandMemory::font_collection_bytes`).
        pub text_caches_bytes: u64,
        /// CPU glyph mask atlas shadow pages, sparse masks, and CPU Windfoil outline texels.
        pub cpu_glyph_atlas_bytes: u64,
    }

    impl RuntimeMemory {
        /// Total estimated per-island CPU heap bytes across all five buckets.
        #[inline]
        pub const fn total_bytes(&self) -> u64 {
            self.retained_tree_bytes
                .saturating_add(self.layout_bytes)
                .saturating_add(self.paint_interaction_bytes)
                .saturating_add(self.text_caches_bytes)
                .saturating_add(self.cpu_glyph_atlas_bytes)
        }
    }

    /// Direction or cause when keyboard focus exits a Rune surface back to the host page under
    /// `App::preserve_host_focus` or `WebIsland::preserve_host_focus`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum FocusExit {
        /// `Tab` reached the end of Rune's focusable controls and is advancing to the next host element.
        Forward,
        /// `Shift+Tab` reached the start of Rune's focusable controls and is returning to the previous host element.
        Backward,
        /// An unhandled `Escape` released Rune focus back to the host page.
        Escape,
    }

    /// Decision returned by `App::on_close_request` and `WindowSpec::on_close_request` when a
    /// native window receives a close request (`WindowEvent::CloseRequested`).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, CloseResponse, el};
    ///
    /// let spec = AppSpec::new("Draft", (480.0, 320.0), || true, |_, _| el());
    /// App::new(spec)
    ///     .on_close_request(|dirty, _| if *dirty { CloseResponse::Defer } else { CloseResponse::Close })
    ///     .run();
    /// ```
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CloseResponse {
        /// Proceed with closing the window as usual (running `App::on_close`, and finishing or
        /// hiding the window according to `App::keep_running`).
        Close,
        /// Keep the window open and commit any state or `Tx` changes made in the hook. Close the
        /// window later with `Tx::close_window`, `AppHandle::close`, or `WindowHandle::close`.
        Defer,
    }

    /// Accessibility preference overrides supplied via `--prefer` or a `{"prefer": {...}}` script
    /// event. `None` leaves the runtime's current value (default `false`, or an active `RUNE_*`
    /// capture preset) untouched.
    #[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
    pub struct PreferPrefs {
        pub reduce_motion: Option<bool>,
        pub reduce_transparency: Option<bool>,
        pub increase_contrast: Option<bool>,
    }

    impl PreferPrefs {
        /// Returns `self` with any unset fields filled from `fallback`.
        #[inline]
        pub const fn merge(self, fallback: Self) -> Self {
            Self {
                reduce_motion: match self.reduce_motion {
                    Some(v) => Some(v),
                    None => fallback.reduce_motion,
                },
                reduce_transparency: match self.reduce_transparency {
                    Some(v) => Some(v),
                    None => fallback.reduce_transparency,
                },
                increase_contrast: match self.increase_contrast {
                    Some(v) => Some(v),
                    None => fallback.increase_contrast,
                },
            }
        }
    }
}

/// Headless foreground hand-off request capture PODs and thread-local lease.
pub mod foreground {
    use std::cell::RefCell;

    /// A foreground hand-off request recorded on the current thread during headless runs or tests
    /// (drained via `Runtime::take_foreground_requests`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ForegroundRequest {
        /// `allow_foreground` was called for a specific process ID (`Some(pid)`) or any process
        /// (`None`, corresponding to Win32 `ASFW_ANY`).
        AllowProcess(Option<u32>),
        /// `bring_window_to_front` was called with a Win32 `HWND` value (`isize`).
        BringWin32WindowToFront(isize),
    }

    struct CaptureSlot {
        #[cfg(any(test, feature = "test-support"))]
        scoped_depth: usize,
        headless_runtimes: usize,
        requests: Vec<ForegroundRequest>,
    }

    rune_core::tls::thread_local! {
        static CAPTURE: RefCell<CaptureSlot> = const {
            RefCell::new(CaptureSlot {
                #[cfg(any(test, feature = "test-support"))]
                scoped_depth: 0,
                headless_runtimes: 0,
                requests: Vec::new(),
            })
        };
    }

    /// RAII lease held by `HostState` while a standalone or headless `Runtime` is alive on the
    /// creating thread.
    ///
    /// Arming on `Runtime::new` / `Runtime::with_text` / `App::headless_runtime` (and disarming on
    /// drop) enables deterministic thread-local capture even in downstream test crates that
    /// compile `rune` without `cfg(test)`, while native windowed hosts keep an unarmed lease so OS
    /// Win32 calls dispatch normally.
    pub struct HeadlessForegroundLease {
        armed: bool,
    }

    impl HeadlessForegroundLease {
        /// Creates an unarmed lease that does not enable thread-local capture.
        #[inline]
        pub const fn unarmed() -> Self {
            Self { armed: false }
        }

        /// Increments the thread-local headless runtime capture count if not already armed.
        #[inline]
        pub fn arm(&mut self) {
            if !self.armed {
                CAPTURE.with(|slot| {
                    slot.borrow_mut().headless_runtimes += 1;
                });
                self.armed = true;
            }
        }

        /// Decrements the thread-local headless runtime capture count if currently armed.
        #[inline]
        pub fn disarm(&mut self) {
            if self.armed {
                CAPTURE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    slot.headless_runtimes = slot.headless_runtimes.saturating_sub(1);
                });
                self.armed = false;
            }
        }
    }

    impl Drop for HeadlessForegroundLease {
        fn drop(&mut self) {
            self.disarm();
        }
    }

    /// Drains and returns all [`ForegroundRequest`]s captured on the current thread.
    pub fn take_requests() -> Vec<ForegroundRequest> {
        CAPTURE.with(|slot| std::mem::take(&mut slot.borrow_mut().requests))
    }

    /// Appends a [`ForegroundRequest`] to the current thread's capture buffer.
    pub fn record_request(request: ForegroundRequest) {
        CAPTURE.with(|slot| slot.borrow_mut().requests.push(request));
    }

    /// Whether the current thread has an armed headless lease or active test capture scope.
    pub fn is_thread_capturing() -> bool {
        CAPTURE.with(|slot| {
            let slot = slot.borrow();
            #[cfg(any(test, feature = "test-support"))]
            if slot.scoped_depth > 0 {
                return true;
            }
            slot.headless_runtimes > 0
        })
    }

    /// Number of armed [`HeadlessForegroundLease`] guards currently alive on this thread.
    #[cfg(any(test, feature = "test-support"))]
    pub fn headless_runtime_count() -> usize {
        CAPTURE.with(|slot| slot.borrow().headless_runtimes)
    }

    /// Runs `f` inside an isolated thread-local foreground capture scope, returning `f`'s output
    /// and every [`ForegroundRequest`] recorded on the current thread during `f`.
    ///
    /// Any outer captured requests are saved and restored when `f` returns or unwinds.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_capture<R>(f: impl FnOnce() -> R) -> (R, Vec<ForegroundRequest>) {
        struct Guard {
            saved: Vec<ForegroundRequest>,
        }

        impl Drop for Guard {
            fn drop(&mut self) {
                let saved = std::mem::take(&mut self.saved);
                CAPTURE.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    slot.scoped_depth = slot.scoped_depth.saturating_sub(1);
                    slot.requests = saved;
                });
            }
        }

        let saved = CAPTURE.with(|slot| {
            let mut slot = slot.borrow_mut();
            slot.scoped_depth += 1;
            std::mem::take(&mut slot.requests)
        });
        let guard = Guard { saved };
        let out = f();
        let captured = take_requests();
        drop(guard);
        (out, captured)
    }
}

/// Pure input classification state machines and PODs.
pub mod input {
    use rune_core::input_scope::press_activation::PlatformActivation;

    use crate::PressActivation;

    /// Per-window focus/press state for classifying [`PressActivation`].
    ///
    /// A window starts [`Self::Unfocused`] until it reports focus (`WindowEvent::Focused(true)`).
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum WindowFocusActivation {
        /// The window has not reported focus, or has lost focus.
        #[default]
        Unfocused,
        /// The window gained focus and has not yet handled a mouse press since.
        JustFocused,
        /// The window is focused and has already handled at least one mouse press since gaining
        /// focus.
        Focused,
    }

    impl WindowFocusActivation {
        /// Updates window focus state from a host `WindowEvent::Focused(focused)` transition.
        #[inline]
        pub fn on_focus(&mut self, focused: bool) {
            *self = match (*self, focused) {
                (_, false) => Self::Unfocused,
                (Self::Unfocused, true) => Self::JustFocused,
                (Self::JustFocused, true) => Self::JustFocused,
                (Self::Focused, true) => Self::Focused,
            };
        }

        /// Classifies a mouse press arriving with `platform`'s word and advances state.
        #[inline]
        pub fn on_mouse_press(&mut self, platform: PlatformActivation) -> PressActivation {
            match *self {
                Self::Unfocused => PressActivation::Activating,
                Self::JustFocused => {
                    *self = Self::Focused;
                    match platform {
                        PlatformActivation::Activating => PressActivation::Activating,
                        PlatformActivation::Ordinary => PressActivation::Ordinary,
                        PlatformActivation::Unknown => PressActivation::Unknown,
                    }
                }
                Self::Focused => match platform {
                    PlatformActivation::Activating => PressActivation::Activating,
                    PlatformActivation::Ordinary | PlatformActivation::Unknown => {
                        PressActivation::Ordinary
                    }
                },
            }
        }
    }
}

/// Window minimize-request state machine and transition types.
pub mod minimize {
    use rune_core::machine::Effects;

    /// A minimize the app asked for, and one a hidden poll holds for the show in the same turn.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub enum Minimize {
        /// Nothing asked.
        #[default]
        None,
        /// Asked; a shell minimizes at its next step.
        Asked,
        /// A hidden poll in a show turn took the ask out of the shell's hands for its own shell,
        /// and holds it for after. `field` is what is in the field meanwhile: an ask that arrived
        /// while that shell ran (a pop-up's callback, say), which the shell takes first.
        #[cfg(not(target_arch = "wasm32"))]
        Held { field: bool },
    }

    /// What became of a minimize.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MinimizeEvent {
        /// `Tx::minimize`, `AppHandle::minimize`, or the standard minimize key.
        Asked,
        /// A poll of a hidden window, in a turn that shows it: it holds the ask for after its
        /// shell.
        #[cfg(not(target_arch = "wasm32"))]
        HeldForShow,
        /// That poll's shell is done: the ask it held is due again.
        #[cfg(not(target_arch = "wasm32"))]
        Returned,
        /// A shell took what waits.
        #[cfg(not(target_arch = "wasm32"))]
        Taken,
        /// The window hid or closed: it takes what waits back out.
        Lost,
    }

    /// What a transition asks for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum MinimizeEffect {
        /// Minimize the window now (`Host::minimize`).
        #[cfg(not(target_arch = "wasm32"))]
        Minimize,
    }

    impl Minimize {
        /// Whether an ask waits at all, held or not.
        #[cfg(any(test, feature = "test-support"))]
        pub fn latched(self) -> bool {
            !matches!(self, Minimize::None)
        }

        /// What waits for a shell now, dev's `minimize_request`. An ask a hidden poll holds is out
        /// of it until that poll's shell is done.
        pub fn field(self) -> bool {
            match self {
                Minimize::None => false,
                Minimize::Asked => true,
                #[cfg(not(target_arch = "wasm32"))]
                Minimize::Held { field } => field,
            }
        }

        /// Steps the minimize state machine, returning whether this shell carries it out now.
        pub fn apply(&mut self, event: MinimizeEvent) -> bool {
            let effects = step(self, event);
            #[cfg(not(target_arch = "wasm32"))]
            {
                effects
                    .into_iter()
                    .any(|effect| effect == MinimizeEffect::Minimize)
            }
            #[cfg(target_arch = "wasm32")]
            {
                let _ = effects;
                false
            }
        }
    }

    /// The one transition. An ask latches in the field. A hidden poll in a show turn takes it and
    /// holds it across its own shell, so that shell takes only what arrives meanwhile; when it
    /// returns the held ask is due again, and the shell after the show takes it once. Hiding or
    /// closing takes what waits back out.
    pub fn step(state: &mut Minimize, event: MinimizeEvent) -> Effects<MinimizeEffect> {
        use Minimize as M;
        use MinimizeEvent as E;
        match (*state, event) {
            (M::None, E::Asked) => {
                *state = M::Asked;
                Effects::none()
            }
            (M::None, _) => Effects::none(),
            (M::Asked, E::Asked) => Effects::none(),
            #[cfg(not(target_arch = "wasm32"))]
            (M::Asked, E::HeldForShow) => {
                *state = M::Held { field: false };
                Effects::none()
            }
            // A second poll in the turn would take the field again, and hold what it finds.
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { field: true }, E::HeldForShow) => {
                *state = M::Held { field: false };
                Effects::none()
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { field: false }, E::HeldForShow) => {
                *state = M::None;
                Effects::none()
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { .. }, E::Asked) => {
                *state = M::Held { field: true };
                Effects::none()
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Asked, E::Taken) => {
                *state = M::None;
                Effects::one(MinimizeEffect::Minimize)
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { field: true }, E::Taken) => {
                *state = M::Held { field: false };
                Effects::one(MinimizeEffect::Minimize)
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { field: false }, E::Taken) => Effects::none(),
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { .. }, E::Returned) => {
                *state = M::Asked;
                Effects::none()
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Asked, E::Returned) => Effects::none(),
            (M::Asked, E::Lost) => {
                *state = M::None;
                Effects::none()
            }
            #[cfg(not(target_arch = "wasm32"))]
            (M::Held { .. }, E::Lost) => {
                *state = M::Held { field: false };
                Effects::none()
            }
        }
    }
}

/// Native-menu string normalization helpers.
pub mod native_menu {
    /// Normalizes an optional app-menu title (`App::app_menu_title` /
    /// `AppHandle::set_app_menu_title`), trimming surrounding whitespace and treating empty or
    /// whitespace-only strings as `None`.
    #[inline]
    pub fn normalize_app_menu_title(title: Option<&str>) -> Option<&str> {
        title.map(str::trim).filter(|s| !s.is_empty())
    }
}

/// Overlay sizing type alias and rect hit helper.
pub mod overlay {
    /// Optional `(min_size, max_size)` logical-point bounds for a content-sized root.
    pub type SizeLimits = (Option<(f32, f32)>, Option<(f32, f32)>);

    /// Returns whether `(x, y)` lies inside the half-open `[left, top, right, bottom]` rectangle.
    #[inline]
    pub fn contains(rect: [f32; 4], x: f32, y: f32) -> bool {
        x >= rect[0] && y >= rect[1] && x < rect[2] && y < rect[3]
    }

    /// How an overlay derives its surface size from its layout content.
    ///
    /// Pass to `OverlaySpec::sizing` (default [`ContentSizing::Fixed`]), optionally bounded by
    /// `OverlaySpec::min_size` and `OverlaySpec::max_size`. `OverlaySpec::fit_content_height` is
    /// shorthand for `.sizing(ContentSizing::FitHeight)`.
    ///
    /// ```no_run
    /// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
    ///
    /// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
    ///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
    /// })
    /// .options(OverlayOptions::default())
    /// .sizing(ContentSizing::Fit)
    /// .max_size((420.0, 320.0));
    /// ```
    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum ContentSizing {
        /// Explicit fixed dimensions from `OverlaySpec::size` or `OverlayHandle::resize` (the
        /// default).
        #[default]
        Fixed,
        /// Fit both width and height to the root element's natural layout size, clamped to
        /// `min_size`, `max_size`, and the target display's sizing bounds (on Windows,
        /// `Display::work_area` for edge placements and full display bounds for
        /// `OverlayPlacement::Rect`; full display bounds on other platforms).
        Fit,
        /// Keep width fixed and fit height to the root element's natural layout height, clamped to
        /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
        FitHeight,
        /// Fit width to the root element's natural layout width and keep height fixed, clamped to
        /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
        FitWidth,
    }

    impl ContentSizing {
        #[inline]
        pub const fn is_fixed(self) -> bool {
            matches!(self, Self::Fixed)
        }

        #[inline]
        pub const fn fits_width(self) -> bool {
            matches!(self, Self::Fit | Self::FitWidth)
        }

        #[inline]
        pub const fn fits_height(self) -> bool {
            matches!(self, Self::Fit | Self::FitHeight)
        }

        #[inline]
        pub const fn fits_any(self) -> bool {
            !matches!(self, Self::Fixed)
        }

        /// Strips any axis owned by the compositor (`width` / `height`) so content sizing fits
        /// only client-sized axes and never fights a compositor-stretched bar or dock axis.
        #[inline]
        pub const fn without_stretched_axes(self, width: bool, height: bool) -> Self {
            match (self.fits_width() && !width, self.fits_height() && !height) {
                (true, true) => Self::Fit,
                (false, true) => Self::FitHeight,
                (true, false) => Self::FitWidth,
                (false, false) => Self::Fixed,
            }
        }
    }
}

/// Quit consent and headless quit-cleanup status PODs.
pub mod quit {
    /// Phase of `App::on_quit_cleanup` observed on a headless `Runtime` via
    /// `Runtime::quit_cleanup_status`.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum QuitCleanupStatus {
        /// No quit cleanup phase has started (the app is still running, quit was deferred, no
        /// `on_quit_cleanup` hook was registered, or `QuitReason::SessionEnd` skipped cleanup up
        /// front).
        #[default]
        Idle,
        /// `on_quit_cleanup` ran and its `QuitCleanup` token is still outstanding before the
        /// configured timeout expires on the runtime clock.
        Waiting,
        /// The `QuitCleanup` token finished (via `QuitCleanup::finish` or `Drop`) before the
        /// timeout expired.
        Completed,
        /// The configured `on_quit_cleanup` timeout expired on the runtime clock before the
        /// `QuitCleanup` token completed.
        TimedOut,
        /// An in-progress interactive cleanup phase was cut short by `QuitReason::SessionEnd`.
        SessionEnd,
    }

    /// Decision returned by `App::on_quit_request`, `App::on_quit_request_with_reason`,
    /// `WindowSpec::on_quit_request`, and `WindowSpec::on_quit_request_with_reason` when macOS
    /// asks whether the application should terminate (Dock Quit, the default Quit menu item /
    /// unhandled ⌘Q, logout, restart, or shutdown).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, QuitResponse, el};
    ///
    /// App::new(AppSpec::new("Notes", (480.0, 320.0), || (true, false), |_, _| el()))
    ///     .on_quit_request(|(dirty, confirm), _| {
    ///         if *dirty { *confirm = true; QuitResponse::Defer } else { QuitResponse::Quit }
    ///     })
    ///     .run();
    /// ```
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum QuitResponse {
        /// Allow the application quit to proceed (running `App::on_quit` and `App::on_close`
        /// as usual, and letting a macOS logout or shutdown continue).
        Quit,
        /// Cancel this quit request, keep the app running, and commit any state or `Tx` changes
        /// made in the hook (for example showing an unsaved-changes confirmation dialog). Resume
        /// later with `Tx::request_quit` / `Tx::quit` or cancel with `Tx::cancel_quit`.
        Defer,
    }

    impl QuitResponse {
        /// Alias for [`QuitResponse::Quit`] expressing consent to proceed with a quit, relaunch,
        /// last-window close, or update handoff.
        #[allow(non_upper_case_globals)]
        pub const Allow: Self = Self::Quit;
    }

    /// Phase of a macOS pre-menu `⌘Q` gesture delivered to `App::on_quit_key` and
    /// `WindowSpec::on_quit_key`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum QuitKeyEvent {
        /// Initial `⌘Q` key press while a Rune window is key. Key repeats while held are swallowed
        /// automatically when `Pressed` returned [`QuitKeyResponse::Consume`].
        Pressed,
        /// The user released `Q` while `⌘` was still held after a consumed press.
        Released,
        /// The held gesture ended without a clean release (`⌘` lifted before `Q`, focus loss, app
        /// deactivation, a native modal or menu tracking session, or another key press).
        Cancelled,
    }

    /// Whether `App::on_quit_key` / `WindowSpec::on_quit_key` consumes a macOS `⌘Q` press before
    /// AppKit invokes the Quit menu item (`terminate:` / `App::on_quit_request`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum QuitKeyResponse {
        /// Swallow the `⌘Q` press (and subsequent repeats) without flashing the app menu.
        Consume,
        /// Leave the `⌘Q` event unhandled so AppKit proceeds to the Quit menu item /
        /// `App::on_quit_request`.
        PassThrough,
    }
}

/// Window-spec and opacity helper re-exports, resize-edge policy POD, and pure key helpers.
pub mod window {
    use rune_core::keys::Mods;

    pub use crate::window::limits::normalize_represented_file;
    pub use crate::window::opacity::resolve_tx_opacity_spring;

    /// Controls whether Rune adds interior pointer resize bands inside a window's edges when the
    /// Wayland compositor draws server-side decorations (`DecorationMode::Server`).
    ///
    /// Configure per window with `App::resize_edges`, `WindowSpec::resize_edges`, or
    /// `WindowOptions::resize_edges`. Defaults to [`ResizeEdges::Auto`].
    ///
    /// Interior resize bands are always skipped when the window is full screen, maximized,
    /// non-resizable, borderless, or already using Rune's own client-side frame. Unlike Rune's
    /// own client-side frame edges, server-decoration resize bands stay outside modal scope so a
    /// press near a window edge while a modal is open dismisses the modal instead of resizing.
    ///
    /// Ignored on macOS, Windows, X11, Wayland `DecorationMode::Client`, iOS, Android, and web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ResizeEdges, el};
    ///
    /// App::new(AppSpec::new("Editor", (800.0, 600.0), || (), |_, _| el()))
    ///     .resize_edges(ResizeEdges::Never)
    ///     .run();
    /// ```
    #[non_exhaustive]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum ResizeEdges {
        /// Framework default: enable interior resize bands (including on tiled sides) on Wayland
        /// `DecorationMode::Server` compositors that draw a frame without exterior grab borders
        /// (currently niri, detected via `NIRI_SOCKET` or `XDG_CURRENT_DESKTOP` containing `niri`),
        /// while leaving compositors with outer grab handles (such as KWin and labwc) untouched so
        /// edge-flush controls and scrollbars keep their hits.
        #[default]
        Auto,
        /// Always add interior resize bands on resizable, non-maximized, non-full-screen Wayland
        /// `DecorationMode::Server` windows, regardless of compositor.
        Always,
        /// Never add Rune's interior resize bands in `DecorationMode::Server`, for apps that draw
        /// their own `.window_resize()` edges.
        Never,
    }

    /// `unmodified` is the key's text with no modifiers held, `None` when the host doesn't know
    /// it; then any text counts as differing. Alt is spent when the text differs from it, Shift
    /// when it does and Ctrl is not held. On Windows, Ctrl+Alt that typed text is AltGr: Ctrl
    /// (with `cmd`, which is Ctrl there) and Alt are spent, and Shift too when it is held and the
    /// text differs. `logo` is never spent, and nothing is without text or for control text
    /// (Enter's `"\r"`, Tab's `"\t"`, Backspace, Escape, Delete), so Alt+Enter keeps Alt and
    /// Shift+Tab keeps Shift.
    pub fn consumed_from(
        windows: bool,
        mods: Mods,
        text: Option<&str>,
        unmodified: Option<&str>,
    ) -> Mods {
        let Some(text) = text.filter(|t| !t.chars().any(char::is_control)) else {
            return Mods::default();
        };
        let differs = unmodified != Some(text);
        if windows && mods.ctrl && mods.alt {
            return Mods {
                ctrl: true,
                cmd: mods.cmd,
                alt: true,
                shift: mods.shift && differs,
                logo: false,
            };
        }
        Mods {
            alt: mods.alt && differs,
            shift: mods.shift && !mods.ctrl && differs,
            ..Mods::default()
        }
    }

    /// Same rule as `web_key_base` for a raw DOM `KeyboardEvent.key` string (`bridge.js` ->
    /// `web_key`).
    pub fn web_key_base_str(name: &str, mods: Mods) -> Option<char> {
        if name == " " {
            return Some(' ');
        }
        web_char_base(name, mods)
    }

    /// Resolves a non-space DOM character string to its lowercased base character under `mods`.
    pub fn web_char_base(s: &str, mods: Mods) -> Option<char> {
        if mods.alt {
            return None;
        }
        let mut chars = s.chars();
        let c = chars.next().filter(|_| chars.next().is_none())?;
        if c.is_control() {
            return None;
        }
        if mods.shift && !c.is_alphabetic() {
            return None;
        }
        Some(crate::input::chord::lower(c))
    }
}
