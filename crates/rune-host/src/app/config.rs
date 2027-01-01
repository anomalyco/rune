//! Runtime-level settings and hooks shared across every `App` and `OverlaySpec`
//! bootstrap site (native window, overlay, web, headless, virtual desktop, playground tests,
//! hot reload and HTML export).

use crate::el::Tx;

/// Normalizes an opt-in frame-rate cap (Hz): positive finite values clamp to at least `1.0` Hz,
/// while zero, negative, NaN and infinite values normalize to `0.0` (uncapped display rate).
#[inline]
#[doc(hidden)] pub fn normalize_fps_cap(fps: f32) -> f32 {
    if fps.is_finite() && fps > 0.0 {
        fps.max(1.0)
    } else {
        0.0
    }
}

/// Converts an opt-in `ambient_fps` rate (Hz) into its target frame period, or `None` when
/// uncapped (zero, negative, non-finite, or so large that its period rounds to zero).
#[inline]
#[doc(hidden)] pub fn ambient_period_from_fps(fps: f32) -> Option<std::time::Duration> {
    let hz = normalize_fps_cap(fps);
    (hz > 0.0)
        .then(|| std::time::Duration::from_secs_f64(1.0 / f64::from(hz)))
        .filter(|period| !period.is_zero())
}

/// Normalizes a wheel-notch scroll distance (window points per line/notch): positive finite
/// values override the platform default; zero, negative, NaN, and infinite values normalize
/// to `None` (platform default).
#[inline]
#[doc(hidden)] pub fn normalize_wheel_line(points: f32) -> Option<f32> {
    rune_el::runtime_pods::app::normalize_wheel_line(points)
}

/// Normalizes a precise trackpad/touchpad scroll multiplier: positive finite values are kept;
/// zero, negative, NaN, and infinite values restore the default `1.0`.
#[inline]
#[doc(hidden)] pub fn normalize_trackpad_scroll_multiplier(multiplier: f32) -> f32 {
    rune_el::runtime_pods::app::normalize_trackpad_scroll_multiplier(multiplier)
}

#[doc(hidden)] pub use crate::runtime::api::{OnFrameLanded, RuntimeConfig};
// Compatibility re-exports kept for callers outside `runtime` during crate extraction.
#[allow(unused_imports)]
#[doc(hidden)] pub use crate::runtime::api::{CoreConfig, OnFileDrag};

impl<S: 'static> crate::App<S> {
    /// In-window handler for pop-up and context menus on platforms where
    /// [`crate::popup_menu_supported`] is `false` (such as Linux), or on macOS and Windows when
    /// opted in via [`Self::in_window_popup_menus`].
    ///
    /// When active (not on `wasm32`), Rune hands every validated pop-up menu request (app
    /// [`Tx::popup_menu`], selectable-text Copy menus, default link/image menus, and text-field
    /// menus when [`Self::on_field_menu`] is unset) as a [`crate::PopupMenuRequest`] to `f` so
    /// the app can render it in-window (for example with `rune_kit::Menu::from_popup_menu`) and
    /// answer with [`Tx::resolve_popup_menu`]. By default (`in_window_popup_menus(false)`),
    /// macOS and Windows keep opening native menus; on `wasm32`, `bridge.js` continues to render
    /// DOM menus.
    ///
    /// ```
    /// use rune::{App, AppSpec, PopupMenuRequest, Tx, el};
    ///
    /// struct S { menu: Option<PopupMenuRequest> }
    /// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { menu: None }, |_, _| el()))
    ///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _tx: &mut Tx| {
    ///         s.menu = Some(req);
    ///     });
    /// ```
    pub fn on_popup_menu(mut self, f: fn(&mut S, PopupMenuRequest, &mut Tx)) -> Self {
        self.runtime.on_popup_menu = Some(f);
        self
    }

    /// Connects a `PopupHost` stored inside the app's state `S` so popups opened with
    /// `PopupHost::open_shared` run their views and handlers directly against the app's single
    /// `S` instance, and changes on either side automatically redraw the other.
    ///
    /// No-op on `wasm32`, where native `PopupHost` surfaces are unavailable.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn popup_host<H: SharedPopupHost>(mut self, host: fn(&mut S) -> &mut H) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.runtime.shared_popup_sync = Some(std::sync::Arc::new(move |state, op, tx| {
                H::shared_popup_op_for(state, host, op, tx)
            }));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = host;
        self
    }

    /// Opts into routing pop-up and context menus through [`Self::on_popup_menu`] and
    /// [`Self::on_field_menu`] on macOS and Windows too instead of opening native `NSMenu` /
    /// Win32 `TrackPopupMenuEx` menus (default `false`).
    ///
    /// When `true`, text-field menus (including `El::field_menu` additions and spelling items),
    /// selectable-text Copy menus, default link/image menus, and [`Tx::popup_menu`] all flow to
    /// [`Self::on_popup_menu`] (with [`Self::on_field_menu`] keeping precedence for text fields
    /// when also registered). If neither hook is registered, native menus still open as before.
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with
    /// [`OverlaySpec::in_window_popup_menus`](crate::OverlaySpec::in_window_popup_menus).
    ///
    /// Web (`wasm32`) keeps rendering `bridge.js` DOM menus, Android keeps yielding text menus
    /// to its native `ActionMode` toolbar, and [`crate::popup_menu_supported`] is unchanged.
    ///
    /// ```
    /// use rune::{App, AppSpec, PopupMenuRequest, Tx, el};
    ///
    /// struct S { menu: Option<PopupMenuRequest> }
    /// let _app = App::new(AppSpec::new("demo", (480.0, 320.0), || S { menu: None }, |_, _| el()))
    ///     .in_window_popup_menus(true)
    ///     .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _tx: &mut Tx| {
    ///         s.menu = Some(req);
    ///     });
    /// ```
    #[inline]
    pub fn in_window_popup_menus(mut self, enabled: bool) -> Self {
        self.runtime.in_window_popup_menus = enabled;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_in_window_popup_menus(&mut self.overlays, enabled);
        self
    }

    /// Controls whether Rune calls glibc's `malloc_trim(0)` off the UI thread on Linux
    /// (`target_env = "gnu"`) — both once after initial startup GPU pipeline compilation and once
    /// after a window or overlay finishes resting.
    ///
    /// Enabled by default (`true`). At rest, Rune releases unused text layouts, glyph runs,
    /// images, dormant scene slots, and GPU caches; on Linux with glibc, fragmented free arena
    /// chunks remain resident in `VmRSS` until `malloc_trim(0)` runs. Rune runs it once per
    /// rest on its shared task pool, coalesced across windows and overlays with a 30 s cooldown,
    /// never on a periodic idle timer.
    ///
    /// While `malloc_trim(0)` runs off the UI thread after rest, glibc locks each arena in turn
    /// while trimming it: on very large freed heaps (~387 MiB), another thread allocating in that
    /// same arena can wait ~14 ms (longer than one 120 Hz frame at 8.3 ms). Apps with allocating
    /// real-time threads can opt out with `.trim_heap_at_rest(false)` or `RUNE_MALLOC_TRIM=0`.
    /// (Rune's own `AudioOutput` worker thread allocates nothing while playing.)
    ///
    /// At runtime Rune probes once whether Rust's global allocator is backed by glibc `malloc`;
    /// binaries using a custom `#[global_allocator]` (such as mimalloc or jemalloc) or an
    /// `LD_PRELOAD` allocator skip the trim automatically unless opted in via
    /// [`Self::trim_c_heap_at_rest`]. Ignored on macOS, Windows, musl, Android, iOS, and `wasm32`.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("Audio", (640.0, 480.0), || (), |_, _| el()))
    ///     .trim_heap_at_rest(false);
    /// ```
    pub fn trim_heap_at_rest(self, enabled: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::rest::set_heap_trim_enabled(enabled);
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        self
    }

    /// Opts in to trimming glibc's C-library arenas on Linux (`target_env = "gnu"`) — both
    /// after initial startup GPU pipeline compilation and at rest — even when the binary uses a
    /// custom Rust `#[global_allocator]` (such as mimalloc or jemalloc).
    ///
    /// By default (`false`), Rune's rest trim skips when its allocator probe detects a custom
    /// global allocator. Apps that link heavy glibc-allocating C libraries (Mesa/Vulkan,
    /// GLib/GIO, fontconfig) can enable this so freed C-library arena pages still return to
    /// `VmRSS` at rest, sharing the same 30 s cooldown, off-UI-thread task pool, and
    /// `.trim_heap_at_rest(false)` / `RUNE_MALLOC_TRIM=0` opt-outs. This setting is
    /// process-wide (the last call wins), resolves `malloc_trim` dynamically via `dlsym`
    /// (a no-op under `crt-static`), and is ignored on macOS, Windows, musl, Android, iOS,
    /// and `wasm32`.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("MimallocApp", (640.0, 480.0), || (), |_, _| el()))
    ///     .trim_c_heap_at_rest(true);
    /// ```
    pub fn trim_c_heap_at_rest(self, enabled: bool) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::rest::set_c_heap_trim_enabled(enabled);
        #[cfg(target_arch = "wasm32")]
        let _ = enabled;
        self
    }

    /// Controls whether whole mouse-wheel notches ease smoothly rather than jumping immediately
    /// for this app's window and overlays (default `true`; reduced motion still jumps).
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with [`OverlaySpec::wheel_glide`](crate::OverlaySpec::wheel_glide).
    /// Touchpad scrolling is unaffected.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_glide(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_glide(mut self, on: bool) -> Self {
        self.runtime.wheel_glide = on;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_glide(&mut self.overlays, on);
        self
    }

    /// Controls whether phased trackpad scroll gestures synthesize elastic edge rubber-band and
    /// release momentum coasting for this app's windows (including shared secondary windows) and
    /// overlays.
    ///
    /// When unset, Rune enables synthesized trackpad momentum on native Linux/BSD windows and
    /// overlays (where the platform does not supply OS momentum phases) and disables it on macOS,
    /// Windows, iOS, Android, web, and headless runtimes. Pass `false` to opt out on Linux/BSD so
    /// trackpad gestures scroll 1:1 clamped to each viewport's ends without rubber-banding or
    /// coasting while keeping springs and transitions enabled.
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with
    /// [`OverlaySpec::trackpad_momentum`](crate::OverlaySpec::trackpad_momentum).
    /// [`Tx::set_trackpad_momentum`](crate::Tx::set_trackpad_momentum) switches it while running.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Chat", (720.0, 540.0), || (), |_, _| el()))
    ///     .trackpad_momentum(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn trackpad_momentum(mut self, on: bool) -> Self {
        self.runtime.trackpad_momentum = Some(on);
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_trackpad_momentum(&mut self.overlays, on);
        self
    }

    /// Sets the default touch and phased-trackpad stretch, bounce, and coast laws for scroll
    /// viewports in this app's windows (including shared secondary windows).
    ///
    /// Individual viewports can override this with
    /// [`El::scroll_physics`](crate::El::scroll_physics). Unless [`Self::trackpad_momentum`] is
    /// explicitly set to `false`, setting custom scroll physics enables phased trackpad handling
    /// across platforms (including macOS, where
    /// [`ScrollPhysics::host_momentum`](crate::ScrollPhysics::host_momentum) chooses whether to
    /// follow or ignore AppKit's momentum events). Discrete mouse-wheel notch scrolling
    /// ([`Self::wheel_glide`]) is unaffected.
    #[inline]
    pub fn scroll_physics(mut self, physics: impl Into<crate::SharedScrollPhysics>) -> Self {
        set_app_scroll_physics(&mut self.runtime, physics.into());
        self
    }

    /// Sets the default keyboard scrolling and [`Tx::scroll_page`](crate::Tx::scroll_page)
    /// settings (arrow-key line step, page step, and optional glide curve) for this app's windows
    /// (including shared secondary windows).
    ///
    /// Individual scroll viewports can override this with [`El::key_scroll`](crate::El::key_scroll),
    /// and [`Tx::set_key_scroll`](crate::Tx::set_key_scroll) updates it while running.
    #[inline]
    pub fn key_scroll(mut self, spec: crate::KeyScroll) -> Self {
        self.runtime.key_scroll = spec;
        self
    }

    /// Sets the default focus-reveal scrolling settings (such as gliding focus reveals) for this
    /// app's windows (including shared secondary windows).
    ///
    /// Individual scroll viewports can override this with
    /// [`El::focus_reveal`](crate::El::focus_reveal), and
    /// [`Tx::set_focus_reveal`](crate::Tx::set_focus_reveal) updates it while running.
    #[inline]
    pub fn focus_reveal(mut self, spec: crate::FocusReveal) -> Self {
        self.runtime.focus_reveal = spec;
        self
    }

    /// Sets the easing curve whole mouse-wheel notches use when [`Self::wheel_glide`] is enabled
    /// for this app's window and overlays (default [`crate::WheelCurve::Chromium`]).
    ///
    /// Overlays added with [`Self::overlay`] (before or after this call) inherit this setting
    /// unless overridden with [`OverlaySpec::wheel_curve`](crate::OverlaySpec::wheel_curve).
    /// [`Tx::set_wheel_curve`](crate::Tx::set_wheel_curve) switches it while running.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WheelCurve, el};
    ///
    /// App::new(AppSpec::new("List", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_curve(WheelCurve::FastStart)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_curve(mut self, curve: crate::WheelCurve) -> Self {
        self.runtime.wheel_curve = curve;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_curve(&mut self.overlays, curve);
        self
    }

    /// Sets how many window points one mouse-wheel line/notch scrolls for this app's window and
    /// overlays, overriding the platform default (Windows `SPI_GETWHEELSCROLLLINES`, 120 pt on
    /// Linux, 40 pt on macOS, and the browser's default CSS line height—fallback 20 pt—on web).
    ///
    /// Positive finite values override the platform default; zero, negative, or non-finite values
    /// restore the platform default. Overlays added with [`Self::overlay`] (before or after this
    /// call) inherit this setting unless overridden with
    /// [`OverlaySpec::wheel_line`](crate::OverlaySpec::wheel_line). Touchpad point
    /// deltas and Ctrl+wheel pinch-zoom (`on_magnify`) are unaffected.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (480.0, 320.0), || (), |_, _| el()))
    ///     .wheel_line(60.0)
    ///     .wheel_glide(false)
    ///     .run();
    /// ```
    #[inline]
    pub fn wheel_line(mut self, points: f32) -> Self {
        let points = normalize_wheel_line(points);
        self.runtime.wheel_line = points;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_wheel_line(&mut self.overlays, points);
        self
    }

    /// Sets a multiplier applied to precise trackpad/touchpad scroll deltas for this app's windows
    /// (including shared secondary windows), overlays, and popups connected via
    /// [`Self::popup_host`] (default `1.0`).
    ///
    /// Positive finite values scale precise deltas before axis locking, `on_wheel`, pan, and
    /// velocity tracking, so release coasting scales too. Zero, negative, or non-finite values
    /// restore `1.0`. Overlays added with [`Self::overlay`] (before or after this call) inherit
    /// this setting unless overridden with
    /// [`OverlaySpec::trackpad_scroll_multiplier`](crate::OverlaySpec::trackpad_scroll_multiplier).
    /// [`Tx::set_trackpad_scroll_multiplier`](crate::Tx::set_trackpad_scroll_multiplier) updates it
    /// while running. Discrete mouse-wheel notches, page scrolls, touchscreen pans, and pinch zoom
    /// (both native pinch gestures and Ctrl+wheel `on_magnify`) are unaffected.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Reader", (720.0, 540.0), || (), |_, _| el()))
    ///     .trackpad_scroll_multiplier(2.0)
    ///     .run();
    /// ```
    #[inline]
    pub fn trackpad_scroll_multiplier(mut self, multiplier: f32) -> Self {
        let multiplier = normalize_trackpad_scroll_multiplier(multiplier);
        self.runtime.trackpad_scroll_multiplier = multiplier;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_trackpad_scroll_multiplier(&mut self.overlays, multiplier);
        self
    }

    /// Controls whether the swap chain synchronises presents to display scanout on desktop
    /// platforms (macOS, Windows, and Linux/BSD; default `true`). Ignored on iOS, Android, and
    /// the web.
    ///
    /// When `false` on desktop, the surface configures `PresentMode::AutoNoVsync`, which resolves
    /// to `Immediate`, then `Mailbox`, then `Fifo` according to the surface's advertised
    /// capabilities:
    /// - On macOS, disables `CAMetalLayer.displaySyncEnabled` on both Rune's native Metal backend
    ///   and `wgpu`'s Metal backend while `CVDisplayLink` and its half-refresh admission guard
    ///   continue to pace submissions to the display refresh grid.
    /// - On Windows and Linux, presents without waiting for vblank so games and benchmarks can
    ///   measure frame cost or cut input latency. Idle windows still draw nothing; animating
    ///   windows pace themselves through their redraw and wake requests.
    ///
    /// Tearing is allowed when vsync is disabled, so vsync stays `true` by default. Applied at
    /// surface creation, Windows CPU-to-GPU handover, and GPU surface reattach.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("LowLatency", (960.0, 640.0), || (), |_, _| el()))
    ///     .vsync(false)
    ///     .run();
    /// ```
    pub fn vsync(mut self, enabled: bool) -> Self {
        self.vsync = enabled;
        self.present_mode = None;
        self
    }

    /// Requests an explicit swap-chain presentation mode (`wgpu::PresentMode`) on native
    /// surfaces (unset by default, preserving Rune's tear-free hardware-vblank pacing).
    ///
    /// Unsupported modes fall back safely (`Mailbox`/`FifoRelaxed`/`Fifo` to `AutoVsync`,
    /// `Immediate` to `AutoNoVsync`). Non-vsync requests (`Immediate`, `AutoNoVsync`) are
    /// ignored on iOS, Android, and the web. Updates [`Self::vsync`] to stay consistent, and
    /// calling [`Self::vsync`] later clears this override. On desktop, `RUNE_PRESENT_MODE` and
    /// `RUNE_VSYNC` override builder settings (`RUNE_PRESENT_MODE` > `RUNE_VSYNC` > builder).
    #[inline]
    pub fn present_mode(mut self, mode: rune_gpu::PresentMode) -> Self {
        set_present_mode_fields(&mut self.present_mode, &mut self.vsync, mode);
        self
    }

    /// Opts into (`true`) or out of (`false`) panicking when duplicate sibling keys are committed
    /// (matching [`Runtime::strict_keys`](crate::Runtime::strict_keys)).
    ///
    /// Off by default (duplicate siblings warn once and repair to `key#dupN`). When unset,
    /// setting `RUNE_STRICT_KEYS=1` (or `RUNE_KEYS_STRICT=1`) enables strict mode without
    /// rebuilding.
    ///
    /// ```
    /// use rune::{App, AppSpec, Env, col, el};
    ///
    /// let spec = AppSpec::new("strict", (200.0, 120.0), || (), |_: &(), _| {
    ///     col().children([el().key("a"), el().key("b")])
    /// });
    /// let mut rt = App::new(spec).strict_keys(true).headless_runtime((200.0, 120.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.duplicate_keys().is_empty());
    /// ```
    pub fn strict_keys(mut self, strict: bool) -> Self {
        self.runtime.strict_keys = Some(strict);
        self
    }

    /// Sets the per-window `(max_bytes, max_entries)` cold memo retention cap for offscreen
    /// `virtual_rows` entries (default `512 KiB` / `256` on desktop; `256 KiB` / `64` on
    /// `wasm32`, `ios`, and `android`).
    ///
    /// Values clamp to the platform's general cold memo ceiling (`16 MiB` / `8,192` on desktop;
    /// `2 MiB` / `256` on `wasm32`, `ios`, and `android`). Cold virtual-row memos stay isolated
    /// from the tab/view SLRU pool and ghost ring, evict immediately when their row is removed
    /// from its list (removals exceeding 1,024 distinct rows in a single commit flush all cold
    /// virtual rows while keeping live rows and tab/view memos intact), and still drain to zero on
    /// idle rest and [`Tx::request_cold_trim`]. Passing
    /// `0` for either bound disables cold retention for virtual rows. Apps with nested memoized
    /// rows across multiple warm tabs (such as Markdown transcripts) can raise this above the
    /// compact default (for example, `(4 << 20, 2048)` on desktop) to avoid evicting unmounted
    /// tab rows on every switch.
    ///
    /// ```
    /// use rune::{App, AppSpec, Env, el};
    ///
    /// let spec = AppSpec::new("rows", (640.0, 480.0), || (), |_: &(), _| el());
    /// let rt = App::new(spec)
    ///     .virtual_row_cold_budget(128 << 10, 64)
    ///     .headless_runtime((640.0, 480.0), Env::default());
    /// assert_eq!(rt.virtual_row_cold_budget(), (128 << 10, 64));
    /// ```
    pub fn virtual_row_cold_budget(mut self, max_bytes: u64, max_entries: usize) -> Self {
        self.runtime.virtual_row_cold_budget =
            rune_el::memo::clamp_virtual_row_cold_budget(max_bytes, max_entries);
        self
    }

    /// Opts into capturing `file:line:col` source locations into [`crate::PanicReport::location`]
    /// when panic recovery ([`Self::recover_panics`], [`Self::recover_panics_with`], or
    /// [`Self::on_panic`]) catches a panic (default `false`).
    ///
    /// Off by default so Rune never touches the process-wide `std::panic::set_hook` unless you
    /// opt in, keeping host crash reporters in full control. When enabled alongside panic
    /// recovery, Rune lazily chains `std::panic::set_hook` once (forwarding unconditionally to
    /// the previously installed hook) and records `PanicHookInfo::location()` only while an
    /// active recovery scope is executing on the panicking thread.
    ///
    /// ```
    /// use rune::{App, AppSpec, el};
    ///
    /// let _app = App::new(AppSpec::new("Embed", (390.0, 844.0), || (), |_, _| el()))
    ///     .recover_panics(true)
    ///     .capture_panic_location(true);
    /// ```
    pub fn capture_panic_location(mut self, enabled: bool) -> Self {
        self.runtime.capture_panic_location = enabled;
        self
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_in_window_popup_menus(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    enabled: bool,
) {
    for overlay in overlays {
        overlay.inherit_in_window_popup_menus(enabled);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_glide(overlays: &mut [Box<dyn crate::overlay::PendingOverlay>], on: bool) {
    for overlay in overlays {
        overlay.inherit_wheel_glide(on);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_trackpad_momentum(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    on: bool,
) {
    for overlay in overlays {
        overlay.inherit_trackpad_momentum(on);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_curve(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    curve: crate::WheelCurve,
) {
    for overlay in overlays {
        overlay.inherit_wheel_curve(curve);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_wheel_line(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    points: Option<f32>,
) {
    for overlay in overlays {
        overlay.inherit_wheel_line(points);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_trackpad_scroll_multiplier(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    multiplier: f32,
) {
    for overlay in overlays {
        overlay.inherit_trackpad_scroll_multiplier(multiplier);
    }
}


#[inline(never)]
fn set_present_mode_fields(
    present_mode: &mut Option<rune_gpu::PresentMode>,
    vsync: &mut bool,
    mode: rune_gpu::PresentMode,
) {
    *present_mode = Some(mode);
    *vsync = !matches!(
        mode,
        rune_gpu::PresentMode::AutoNoVsync | rune_gpu::PresentMode::Immediate
    );
}


#[inline(never)]
fn set_app_scroll_physics(cfg: &mut CoreConfig, physics: crate::SharedScrollPhysics) {
    cfg.scroll_physics = Some(physics);
    cfg.trackpad_momentum.get_or_insert(true);
}

use rune_el::popup_menu::PopupMenuRequest;

/// Implemented by `PopupHost` so [`App::popup_host`](crate::App::popup_host) can synchronize
/// shared-state popups against the app's state `S` without coupling `rune-host` to `rune-shell`.
pub trait SharedPopupHost: 'static {
    #[doc(hidden)]
    fn sync_shared_for<S: 'static>(
        state: &mut S,
        host: fn(&mut S) -> &mut Self,
        parent_commit_gen: u64,
        tx: &mut Tx,
    ) -> bool;

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    fn shared_popup_op_for<S: 'static>(
        state: &mut S,
        host: fn(&mut S) -> &mut Self,
        op: crate::runtime::api::shared_popup::SharedPopupOp,
        tx: &mut Tx,
    ) -> crate::runtime::api::shared_popup::SharedPopupOutcome {
        use crate::runtime::api::shared_popup::{SharedPopupOp, SharedPopupOutcome};
        match op {
            SharedPopupOp::Sync(req) => SharedPopupOutcome {
                mutated: Self::sync_shared_for(state, host, req.parent_commit_gen, tx),
                ..Default::default()
            },
            SharedPopupOp::ForwardInput(_)
            | SharedPopupOp::BlurAll
            | SharedPopupOp::ParentClosed => SharedPopupOutcome::default(),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    fn shared_popup_op_with<S: 'static>(
        _state: &mut S,
        _host: &dyn Fn(&mut S) -> &mut Self,
        _op: crate::runtime::api::shared_popup::SharedPopupOp,
        _tx: &mut Tx,
    ) -> crate::runtime::api::shared_popup::SharedPopupOutcome {
        Default::default()
    }
}
