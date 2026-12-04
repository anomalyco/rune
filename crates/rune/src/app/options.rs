//! Window, rendering, pacing, input, and platform option builders on [`App`].

use super::*;

impl<S: 'static> App<S> {
    /// Composite this window's translucent fills, blurs, shadows, images, video and text in
    /// sRGB (gamma) space instead of linear light, matching CSS and Core Animation over dark
    /// backgrounds, as CoreText does. On by default. With a `Compositor`, `Frame::srgb_blend`
    /// says which encoding its passes must match.
    pub fn srgb_blend(mut self, enabled: bool) -> Self {
        self.runtime.srgb_blend = enabled;
        self
    }

    /// Maximum number of native `El::system_material` views this window may host at once
    /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64).
    ///
    /// Visible material elements past this limit draw their fallback fill (or neutral tint),
    /// report [`ElementInfo::material_fallback`](crate::ElementInfo::material_fallback), emit
    /// `"materialFallback": true` in `--tree` JSON, and log a one-time notice to stderr when
    /// native materials are active. Passing `0` disables native material views for this window.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Notifications", (360.0, 520.0), || (), |_, _| el()))
    ///     .max_native_materials(8)
    ///     .run();
    /// ```
    pub fn max_native_materials(mut self, max: usize) -> Self {
        self.runtime.max_native_materials = crate::system_material::clamp_max_native_materials(max);
        self
    }

    /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation
    /// (`0.0`, default = full display rate; positive finite values clamp to at least `1.0` Hz,
    /// non-positive or non-finite values normalize to `0.0`).
    ///
    /// `30.0` Hz is recommended because it divides both 60 Hz and 120 Hz displays cleanly without
    /// beat judder (Apple WWDC21 Session 10147), though any positive rate (such as `40.0`) is
    /// accepted. When another animation runs alongside a word fade, the fade rides along at that
    /// animation's full rate; once the fade finishes, the runtime clears its wake and draws
    /// nothing at rest. Applies across macOS, Windows, Linux, and web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, text};
    ///
    /// let spec = AppSpec::new("Chat", (720.0, 540.0), String::new, |s, _| {
    ///     text(s.as_str()).wrap().reveal(0.2)
    /// });
    /// App::new(spec).reveal_fps(30.0).run();
    /// ```
    pub fn reveal_fps(mut self, fps: f32) -> Self {
        self.runtime.reveal_fps = RuntimeConfig::<S>::normalize_reveal_fps(fps);
        self
    }

    /// How this app's windows and overlays rasterise and place glyphs (see [`crate::FontSmoothing`]):
    /// `On` by default on macOS and in a Mac's browser, `WindfoilChromium` elsewhere.
    /// `ConfiguredOverlay::font_smoothing` overrides it per overlay, and
    /// `Tx::set_font_smoothing` switches it while running.
    pub fn font_smoothing(mut self, mode: crate::FontSmoothing) -> Self {
        self.runtime.font_smoothing = mode;
        #[cfg(not(target_arch = "wasm32"))]
        for overlay in &mut self.overlays {
            overlay.inherit_font_smoothing(mode);
        }
        self
    }

    /// Opt-in preferred colour emoji font family (or comma-separated CSS family list) tried first
    /// for emoji graphemes (`Emoji_Presentation`, `U+FE0F`, ZWJ sequences, keycaps, skin tones,
    /// and regional-indicator flags) across every text slot (`Family::Sans`, `Family::Mono`,
    /// `Family::SystemMono`, `Family::Named`, and inline mono spans).
    ///
    /// Precedence for emoji graphemes is: this explicit `emoji_family` first, then any colour
    /// emoji font explicitly named in the active family stack (`AppSpec::families`,
    /// `Tx::set_font_families`, or `Family::Named`), then the lazily loaded system emoji font,
    /// then the active text stack. Plain text symbols without `U+FE0F` (such as `❤` or
    /// `☺\u{FE0E}`) keep their monochrome text faces. Uncovered emoji still fall back to the
    /// system emoji font, and the system emoji font is not loaded when every emoji in a string is
    /// already covered.
    ///
    /// Passing an empty or whitespace-only string normalizes to `None` (default system emoji
    /// fallback). Switch or clear at runtime with [`Tx::set_emoji_family`] or
    /// [`Runtime::set_emoji_family`](crate::Runtime::set_emoji_family).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// let spec = AppSpec::new("Chat", (640.0, 480.0), || (), |_, _| el());
    /// App::new(spec).emoji_family("Twemoji").run();
    /// ```
    pub fn emoji_family(mut self, family: impl Into<String>) -> Self {
        let family = family.into();
        self.runtime.emoji_family = crate::text::normalize_emoji_family(Some(&family));
        self
    }

    /// Registers a per-script fallback font family (or comma-separated CSS family list) for ISO
    /// 15924 `script` (such as `*b"Hebr"`, `*b"Arab"`, `*b"Deva"`, `*b"Hani"`, `*b"Grek"`, or
    /// `*b"Zmth"`).
    ///
    /// Registered script fallback families are tried **after** a run's own families and **before**
    /// monospace-script, symbol, math, and OS system fallbacks, so Latin/body text stays on the
    /// primary font. Repeated calls for the same script append deduplicated families in order.
    pub fn script_fallback(mut self, script: impl Into<crate::ScriptTag>, family: impl AsRef<str>) -> Self {
        let key = script.into().as_bytes();
        let names = crate::text::parse_script_families(family.as_ref());
        if !names.is_empty() {
            let slot = self.runtime.script_fallbacks.entry(key).or_default();
            for name in names {
                if !slot.contains(&name) {
                    slot.push(name);
                }
            }
        }
        self
    }

    /// Registers multiple `(script, family)` fallback entries (see [`Self::script_fallback`]).
    pub fn script_fallbacks<T, F>(mut self, entries: impl IntoIterator<Item = (T, F)>) -> Self
    where
        T: Into<crate::ScriptTag>,
        F: AsRef<str>,
    {
        for (script, family) in entries {
            self = self.script_fallback(script, family);
        }
        self
    }

    /// Configure this window's frame. Overlays retain their own native behaviour.
    pub fn chrome(mut self, chrome: crate::Chrome) -> Self {
        self.chrome = chrome;
        self
    }

    /// Draw this window's titlebar in the view, `Titlebar::height` points tall, with the
    /// window's own controls over it (see [`crate::Titlebar`]): macOS keeps its traffic lights,
    /// Windows gets caption buttons Rune draws, and `Cx::chrome_insets` says what they take.
    /// Mark the band `.window_drag()`.
    pub fn titlebar(mut self, titlebar: crate::Titlebar) -> Self {
        self.titlebar = Some(titlebar);
        self
    }

    /// Options for this app's window (transparency, size limits, resizability, ...).
    /// `WindowSpec::from_app` starts from them, and `WindowSpec::options` replaces them. On web
    /// and Android, [`WindowOptions::transparent`](crate::WindowOptions::transparent) makes the
    /// canvas or `RuneView` surface transparent so content behind it shows through; desktop-only
    /// fields (size limits, resizability, placement) are ignored.
    pub fn window_options(mut self, options: crate::WindowOptions) -> Self {
        self.window_options = options; self.placement.override_from_options(&self.window_options);
        self
    }

    /// Size the window's height to its content, as SwiftUI's `.windowResizability(.contentSize)`
    /// does: the root lays out at its natural height for the window's width, the window opens
    /// at that height and follows it when the content changes, on the change's spring like
    /// `Tx::resize_window`. Give the root no fixed or `fill` height. Users still set the width.
    pub fn fit_content_height(mut self) -> Self {
        self.fit_content_height = true;
        self
    }

    /// Keep this window's content area at `ratio = (width, height)` while the user resizes it
    /// (for example `(9.0, 19.5)` for a portrait device preview), composing with the window's
    /// minimum and maximum content sizes. Retained across native window recreation; update or
    /// clear at runtime with [`Tx::set_window_aspect_ratio`](crate::Tx::set_window_aspect_ratio)
    /// or [`WindowHandle::set_aspect_ratio`](crate::WindowHandle::set_aspect_ratio).
    ///
    /// Enforced during user resizes on macOS (`NSWindow.contentAspectRatio`), Windows
    /// (`WM_SIZING` content-area adjustment), and X11 (`WM_NORMAL_HINTS` `PAspect`); Wayland
    /// exposes no toplevel aspect-ratio protocol for user drags. Programmatic resizes
    /// ([`Tx::resize_window`](crate::Tx::resize_window),
    /// [`WindowHandle::resize`](crate::WindowHandle::resize)) that overflow the screen's usable
    /// area (or `max_size`) also scale their content area down proportionally at this ratio
    /// without shrinking below `min_size`. Ignored on iOS, Android, and the web. Non-positive
    /// or non-finite values clear the constraint.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Device", (360.0, 780.0), || (), |_, _| el()))
    ///     .aspect_ratio((9.0, 19.5))
    ///     .run();
    /// ```
    pub fn aspect_ratio(mut self, ratio: (f32, f32)) -> Self {
        self.aspect_ratio = crate::window::spec::sanitize_aspect_ratio(Some(ratio));
        self
    }

    /// Ask a tiling window manager to float the window when it opens, with no window rule.
    /// On Linux the window maps at a fixed size (its minimum equals its maximum), which
    /// sway, Hyprland, niri and i3 float; once its first frame is shown, the window's own
    /// minimum and maximum apply and the user can resize it. Ignored elsewhere.
    pub fn float_on_open(mut self) -> Self {
        self.float_on_open = true;
        self
    }

    /// Override the desktop application id this window reports (Wayland `app_id`, X11 `WM_CLASS`,
    /// and Wayland `xdg_activation_v1` token requests) so compositor window rules can match this
    /// window independently of the process-wide [`crate::set_app_id`].
    ///
    /// Retained across native window recreation (such as Wayland hide/reopen and
    /// [`App::release_gpu_when_closed`]). Passing an empty or whitespace-only string clears the
    /// override so the window falls back to [`crate::set_app_id`]. Ignored on macOS, Windows,
    /// iOS, Android, and the web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WindowSpec, el};
    ///
    /// rune::set_app_id("io.example.Main");
    /// let app = App::new(AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| el()))
    ///     .app_id("io.example.Main.FileChooser");
    /// let _spec = WindowSpec::from_app("chooser", app);
    /// ```
    pub fn app_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        self.app_id = crate::windows::normalize_app_id(Some(&id));
        self
    }

    /// The window's first open shows it without taking focus or activating the app, so the
    /// window the user works in keeps its keys and a press it holds. A later `open` or `focus`
    /// activates it. macOS and Windows; elsewhere the window manager decides.
    pub fn open_inactive(mut self) -> Self {
        self.open_inactive = true;
        self
    }

    /// Open the window maximized, as a window saved maximized reopens. The size it opens at
    /// stays what restoring it returns to.
    pub fn maximized(mut self, maximized: bool) -> Self {
        self.open_as = self.open_as.maximized(maximized);
        self
    }

    /// Open the window full screen, as a window saved full screen reopens (Electron's
    /// `setFullScreen(true)`): borderless over the display it opens on, on Windows and Linux.
    /// Leaving full screen returns to the frame it opened at, maximized if `maximized` is on too.
    pub fn full_screen(mut self, full_screen: bool) -> Self {
        self.open_as = self.open_as.full_screen(full_screen);
        self
    }

    /// Send modifier keys pressed and released on their own (`Key::Modifier`, with the side)
    /// to `on_key` and the focused input's key handler, for hold-to-talk on Fn or Right Option,
    /// or a Shift or Alt tap. [`Tx::key_inferred`](crate::Tx::key_inferred) marks releases
    /// inferred from a modifier-state change or focus loss rather than a physical key-up, so
    /// tap handlers can ignore them. Off by default, since handlers written without it may act
    /// on any key.
    pub fn modifier_keys(mut self) -> Self {
        self.runtime.modifier_keys = true;
        self
    }

    /// Opt into hardware media transport keys ([`Key::Media`](crate::Key::Media): Play/Pause,
    /// Play, Pause, Next, Previous, Stop, Fast Forward, Rewind) in `on_key`, `El::on_key`,
    /// `El::on_key_preview`, `El::on_key_up`, and `Chord`.
    ///
    /// Off by default so apps that do not control media playback receive no new keys and, on
    /// macOS, never install the local `NSEventTypeSystemDefined` monitor that claims system
    /// media keys while the window is key. Text fields ignore media keys so they still reach
    /// `on_key` while typing.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Key, MediaKey, el};
    ///
    /// let spec = AppSpec {
    ///     on_key: Some(|playing: &mut bool, ev, _| {
    ///         if ev.key == Key::Media(MediaKey::PlayPause) {
    ///             *playing = !*playing;
    ///             return true;
    ///         }
    ///         false
    ///     }),
    ///     ..AppSpec::new("Player", (480.0, 320.0), || false, |_, _| el())
    /// };
    /// App::new(spec).media_keys().run();
    /// ```
    pub fn media_keys(mut self) -> Self {
        self.runtime.media_keys = true;
        self
    }

    /// Tab and Shift-Tab visit every focusable control, buttons included, whatever the system's
    /// keyboard navigation setting. Off (the default), Tab follows macOS: with Keyboard
    /// navigation off it visits only text fields and lists (and Option-Tab every control, with
    /// [`Cx::option_tab`](crate::Cx::option_tab)).
    pub fn tab_visits_controls(mut self, on: bool) -> Self {
        self.runtime.tab_visits_controls = on;
        self
    }

    /// A window-wide keymap: hears every key going down before anything that has focus does (a
    /// field, a control's `El::on_key`, focus navigation, a modal's Escape), as a web page's
    /// capture-phase `keydown` on `window` or AppKit's key equivalents. Return true to take
    /// the key; a key it leaves goes on as it would without it (the "Key routing" order in the
    /// README). Keys mid-composition stay the input method's; repeats arrive as they do for
    /// `on_key` (`Tx::key_repeat`). [`Tx::text_focused`] says when a text
    /// field has focus, so its typing and editing keys stay its own, and [`Tx::focused`] and
    /// [`Tx::focus_within`] where focus is, for bindings that belong to one region.
    ///
    /// ```
    /// # use rune::{AppSpec, Key, KeyEvent, Tx, el};
    /// # struct App { palette: bool }
    /// # let spec = AppSpec::new("App", (640.0, 480.0), || App { palette: false }, |_, _| el());
    /// # let app = rune::App::new(spec);
    /// # let _ =
    /// app.on_key_capture(|s: &mut App, ev: &KeyEvent, _: &mut Tx| {
    ///     if ev.key == Key::Escape && s.palette {
    ///         s.palette = false;
    ///         return true;
    ///     }
    ///     false
    /// })
    /// # ;
    /// ```
    pub fn on_key_capture(mut self, f: fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool) -> Self {
        self.runtime.on_key_capture = Some(f);
        self
    }

    /// Native and portable options together, including `WindowOptions::launcher_panel()`.
    pub fn configured_options(mut self, options: crate::ConfiguredWindowOptions) -> Self {
        self.window_options = options.options; self.placement.override_from_options(&self.window_options);
        self.macos_window = options.native;
        self.windows_window = options.windows;
        if let Some(edges) = options.resize_edges { self.resize_edges = edges; }
        self.transient.merge_from(options.transient);
        self
    }

    /// Native window policy, also retained by a single-window App.
    pub fn macos_window(mut self, options: crate::MacWindowOptions) -> Self {
        self.macos_window = options;
        self
    }

    /// Win32 native window policy, retained across recreation and ignored on other platforms.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, WindowsWindowOptions, el};
    ///
    /// App::new(AppSpec::new("Panel", (320.0, 200.0), || (), |_, _| el()))
    ///     .windows_window(WindowsWindowOptions::default().no_activate(true).tool_window(true))
    ///     .run();
    /// ```
    pub fn windows_window(mut self, options: crate::WindowsWindowOptions) -> Self {
        self.windows_window = options;
        self
    }

    /// Excludes this window from screen captures on Windows (`WDA_EXCLUDEFROMCAPTURE`) and macOS
    /// (`NSWindowSharingNone`), applied before the window first shows and reapplied on native
    /// recreation. `false` explicitly restores normal capture visibility. Ignored on Linux and web.
    ///
    /// When set, this takes precedence over `WindowsWindowOptions::exclude_from_capture` and
    /// `MacWindowOptions::exclude_from_capture`; when unset, those platform options still apply.
    /// Toggle at runtime with [`WindowHandle::set_exclude_from_capture`](crate::WindowHandle::set_exclude_from_capture).
    /// Capture exclusion is native best effort, not a security boundary.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Private Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .exclude_from_capture(true)
    ///     .run();
    /// ```
    pub fn exclude_from_capture(mut self, exclude: bool) -> Self {
        self.exclude_from_capture = Some(exclude);
        self
    }

    /// Requests that the platform keep the display awake while this window is shown (default
    /// `false`). Toggle at runtime with [`Tx::set_keep_awake`](crate::Tx::set_keep_awake) or
    /// [`WindowHandle::set_keep_awake`](crate::WindowHandle::set_keep_awake).
    ///
    /// Held while the window is shown and released cleanly on disable, hide, close, or drop:
    /// macOS uses `IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep)`,
    /// Windows uses refcounted `SetThreadExecutionState`, Linux Wayland binds
    /// `zwp_idle_inhibit_manager_v1` on the window's `wl_surface`, Linux X11 uses D-Bus
    /// `org.freedesktop.ScreenSaver` when `dbus` is enabled, and web uses the Screen Wake Lock
    /// API (`navigator.wakeLock`). Fails soft if the platform manager is unavailable.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Wall", (1280.0, 720.0), || (), |_, _| el()))
    ///     .keep_awake(true)
    ///     .run();
    /// ```
    pub fn keep_awake(mut self, keep_awake: bool) -> Self {
        self.keep_awake = keep_awake;
        self
    }

    /// Preferred native light or dark chrome for this window, applied on creation and retained
    /// across native recreation. Defaults to [`ColorScheme::System`](crate::ColorScheme::System).
    ///
    /// On Windows this controls the native titlebar (`DWMWA_USE_IMMERSIVE_DARK_MODE`), on macOS
    /// `NSWindow.appearance`, on Wayland client-side decorations, and on X11
    /// `_GTK_THEME_VARIANT`. Update at runtime with
    /// [`Tx::set_color_scheme`](crate::Tx::set_color_scheme) or
    /// [`WindowHandle::set_color_scheme`](crate::WindowHandle::set_color_scheme), or override
    /// the whole app with [`AppHandle::set_color_scheme`](crate::AppHandle::set_color_scheme).
    /// Ignored on web and headless.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ColorScheme, el};
    ///
    /// App::new(AppSpec::new("Notes", (480.0, 360.0), || (), |_, _| el()))
    ///     .color_scheme(ColorScheme::Dark)
    ///     .run();
    /// ```
    pub fn color_scheme(mut self, scheme: crate::ColorScheme) -> Self {
        self.color_scheme = scheme;
        self
    }

    /// Opt-in whole-window system backdrop material ([`WindowBackdrop`](crate::WindowBackdrop)),
    /// applied on creation and retained across native window recreation. Defaults to
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None).
    ///
    /// On Windows 11 Build 22621+ transparent DirectComposition GPU windows
    /// (`WindowOptions { transparent: true, .. }`), this applies the documented
    /// `DWMWA_SYSTEMBACKDROP_TYPE` attribute. Views read [`Cx::window_backdrop`](crate::Cx::window_backdrop)
    /// to see whether the OS accepted the backdrop attribute.
    ///
    /// By Microsoft design, Windows draws Mica, Mica Alt, and Desktop Acrylic only while the window
    /// is the foreground window and shows its own solid neutral fallback when unfocused (so a
    /// non-activating window or overlay that never takes focus never shows the live material, even
    /// while `cx.window_backdrop().is_active()` is `true`). Pair `cx.window_backdrop()` with
    /// [`App::on_focus`](Self::on_focus) or [`El::on_window_focus`](crate::El::on_window_focus)
    /// when a view needs to distinguish "backdrop active and focused" from "backdrop active".
    /// Update at runtime with [`Tx::set_window_backdrop`](crate::Tx::set_window_backdrop) or
    /// [`WindowHandle::set_window_backdrop`](crate::WindowHandle::set_window_backdrop).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Color, WindowBackdrop, WindowOptions, el};
    ///
    /// struct State { focused: bool }
    ///
    /// let opts = WindowOptions { transparent: true, ..Default::default() };
    /// let spec = AppSpec::new("Notes", (800.0, 600.0), || State { focused: true }, |s, cx| {
    ///     // Check `s.focused` as well if you want a custom fill instead of Windows' flat
    ///     // unfocused fallback while the window is in the background.
    ///     let bg = if cx.window_backdrop().is_active() && s.focused {
    ///         Color::TRANSPARENT
    ///     } else {
    ///         rune::tok::theme(cx.system_dark()).bg
    ///     };
    ///     el().w_full().h_full().fill(bg)
    /// });
    /// App::new(spec)
    ///     .window_options(opts)
    ///     .window_backdrop(WindowBackdrop::Mica)
    ///     .on_focus(|s, focused, _| s.focused = focused)
    ///     .run();
    /// ```
    pub fn window_backdrop(mut self, backdrop: crate::WindowBackdrop) -> Self {
        self.window_backdrop = backdrop;
        self
    }

    /// Controls CPU-first startup and GPU handover for this app's window ([`crate::CpuFirst`]).
    ///
    /// Defaults to [`crate::CpuFirst::Auto`], which opens opaque Windows/Linux windows and
    /// full-window web pages on `CpuPainter` before handing over to the GPU in the background.
    /// [`crate::CpuFirst::Only`] keeps opaque windows on `CpuPainter` without starting background
    /// GPU handover on idle (on Windows and Linux, a frame that hits a GPU-only feature still
    /// triggers GPU handover so it can render; on web, stays on the 2D canvas without requesting
    /// WebGPU/WebGL2). [`crate::CpuFirst::Off`] skips CPU-first startup and opens directly on the
    /// GPU without falling back to the CPU renderer. Transparent windows always open on the GPU
    /// on Windows and whenever a GPU surface can be made on Linux; on Linux under `Auto` or `Only`
    /// (with automatic adapter selection), a visible transparent window whose pre-swapchain GPU
    /// startup fails falls back to `CpuPainter` with alpha buffers (or 24-bit opaque if X11 gives
    /// no 32-bit visual). On macOS, opens on `CpuPainter` when no Metal device exists or under
    /// `CpuFirst::Only`. Ignored on iOS, headless runs, and inline/document web pages.
    ///
    /// `RUNE_CPU_FIRST` (or `globalThis.RUNE_CPU_FIRST` on web) overrides this setting without a
    /// rebuild (`0`/`off`, `only`, `auto`), matching `RUNE_GPU_BACKEND`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, CpuFirst, el};
    ///
    /// App::new(AppSpec::new("Plan", (960.0, 640.0), || (), |_, _| el()))
    ///     .cpu_first(CpuFirst::Only)
    ///     .run();
    /// ```
    pub fn cpu_first(mut self, mode: crate::CpuFirst) -> Self {
        self.cpu_first = mode;
        self
    }



    /// Names the optional effect GPU pipelines this app's windows and overlays compile in the
    /// background before their first use ([`PrewarmEffects`](crate::PrewarmEffects)): isolated
    /// layers (`Rgba16Float`), `Blend::PlusLighter`, Gaussian layer blur, and
    /// `El::backdrop_blur`. `true` names all four.
    ///
    /// Defaults to none, so an app pays no background pipeline-compile CPU, driver memory, or
    /// worker thread for effects it never draws. Name the effects the app does draw so that
    /// the first frame that shows one (a frosted button fading in mid-scroll) does not stall
    /// while the driver compiles its pipelines: they compile on a low-priority thread once
    /// the window has drawn its first frames and rests, and a frame that needs one sooner
    /// compiles it as before, once. Ignored on `wasm32`.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, PrewarmEffects, el};
    ///
    /// App::new(AppSpec::new("Frosted", (640.0, 480.0), || (), |_, _| el()))
    ///     .prewarm_effects(PrewarmEffects::BACKDROP_BLUR)
    ///     .run();
    /// ```
    pub fn prewarm_effects(mut self, effects: impl Into<crate::PrewarmEffects>) -> Self {
        self.prewarm_effects = effects.into();
        #[cfg(not(target_arch = "wasm32"))]
        for overlay in &mut self.overlays {
            overlay.set_prewarm_effects(self.prewarm_effects);
        }
        self
    }

    /// Draws with `backend` on macOS. Without a call, a Mac app draws with Rune's native Metal
    /// backend (the `metal-backend` feature, on by default), so `GpuBackend::Wgpu` opts out;
    /// `GpuBackend::Metal` needs the feature. `RUNE_GPU_BACKEND=wgpu` or `=metal` overrides it
    /// without a rebuild. It applies to every GPU the process makes from here on, and a
    /// `prewarm_gpu` already running on the other backend starts over on this one; an app that
    /// opts out calls `rune::prewarm_gpu_on(GpuBackend::Wgpu)` first in `main` instead of
    /// `prewarm_gpu()` to avoid the restart. An iOS app, which embeds a `LayerHost` instead,
    /// calls `rune::prewarm_gpu_on`. Does nothing elsewhere.
    pub fn gpu_backend(self, backend: crate::GpuBackend) -> Self {
        crate::render::choose_gpu_backend(backend);
        self
    }

    /// Sets the startup GPU suballocation policy for wgpu devices ([`crate::GpuMemoryPolicy`]).
    ///
    /// Without a call, Rune uses [`crate::GpuMemoryPolicy::MemoryUsage`]. Call this (or
    /// [`crate::set_gpu_memory_policy`] before [`crate::prewarm_gpu`], [`crate::warm_gpu`], or
    /// [`crate::warm_gpu_cache`]) to pick [`crate::GpuMemoryPolicy::Performance`] or a
    /// [`crate::GpuMemoryPolicy::Manual`] block-size range before windows or overlays create
    /// their GPU devices.
    ///
    /// Applies process-wide to every wgpu device created from here on, and restarts or discards
    /// any prewarmed or parked device built under a different policy. Honored by D3D12 (Windows)
    /// and Vulkan (Linux); ignored by Rune's native Metal backend, wgpu's Metal backend, and
    /// web backends. Resources larger than a `Manual` block range still succeed via dedicated
    /// allocations.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, GpuMemoryPolicy, el};
    ///
    /// App::new(AppSpec::new("Low memory", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_memory_policy(GpuMemoryPolicy::Manual {
    ///         block_size: (4 * 1024 * 1024)..(8 * 1024 * 1024),
    ///     })
    ///     .run();
    /// ```
    pub fn gpu_memory_policy(self, policy: crate::GpuMemoryPolicy) -> Self {
        crate::render::set_gpu_memory_policy(policy);
        self
    }

    /// Customizes the `wgpu::Limits` requested for GPU devices created from here on, process-wide
    /// (see [`crate::set_gpu_limits`]).
    ///
    /// `modify(adapter, limits)` starts from Rune's baseline limits; results are clamped to
    /// `[runes_own, adapter]` with feature-gated limits guarded by `required_features`. Restarts
    /// or discards any prewarmed or parked device so windows and overlays get the new limits.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("CAD", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_limits(|adapter, limits| {
    ///         limits.max_texture_array_layers = adapter.max_texture_array_layers;
    ///     })
    ///     .run();
    /// ```
    pub fn gpu_limits(
        self,
        modify: impl Fn(&wgpu::Limits, &mut wgpu::Limits) + Send + Sync + 'static,
    ) -> Self {
        crate::render::set_gpu_limits(modify);
        self
    }

    /// Sets the preferred GPU power class (`wgpu::PowerPreference`) for adapters chosen from now
    /// on, process-wide (see [`crate::set_gpu_power_preference`]).
    ///
    /// Without a call (or with [`wgpu::PowerPreference::None`]), Rune keeps its default automatic
    /// selection (compositor device, primary display GPU, then `LowPower` on native; browser
    /// default on the web). Passing [`wgpu::PowerPreference::HighPerformance`] or
    /// [`wgpu::PowerPreference::LowPower`] applies right after `WGPU_ADAPTER_NAME` and
    /// `WGPU_POWER_PREF` so users can still override it, and restarts or discards any prewarmed or
    /// parked device built under a different preference.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el, wgpu};
    ///
    /// App::new(AppSpec::new("CAD", (640.0, 480.0), || (), |_, _| el()))
    ///     .gpu_power_preference(wgpu::PowerPreference::HighPerformance)
    ///     .run();
    /// ```
    pub fn gpu_power_preference(self, preference: wgpu::PowerPreference) -> Self {
        crate::render::set_gpu_power_preference(preference);
        self
    }

    /// Sets how many idle worker threads Rune's shared native task pool keeps alive indefinitely
    /// (default `2`).
    ///
    /// Applies process-wide from here on, including to idle workers already waiting in the pool.
    /// Passing `0` lets every worker retire ten seconds after its last task (running
    /// [`crate::task::on_idle`] on its way out whenever it ran work since its last tidy); the next
    /// [`crate::task::spawn`] starts a worker on demand. Ignored on the web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (640.0, 480.0), || (), |_, _| el()))
    ///     .task_pool_keep_threads(0)
    ///     .run();
    /// ```
    pub fn task_pool_keep_threads(self, keep: usize) -> Self {
        crate::task::set_keep_threads(keep);
        self
    }

    /// macOS: run as an accessory (menu-bar) app: no Dock icon, no default menu bar, and
    /// launching doesn't activate the app or take focus. The app installs its own menu if it
    /// wants one (`standard_menus` gives it Close, Minimize and Edit), and may change the
    /// activation policy later. No effect on other platforms.
    pub fn accessory(mut self) -> Self {
        self.accessory = true;
        self
    }

    /// macOS: add the standard menu items every Mac app has to the menu bar of this process
    /// (hidden for an accessory app, whose key equivalents still work): an Edit menu (Undo ⌘Z,
    /// Redo ⇧⌘Z, Cut, Copy, Paste, Select All) and Window › Minimize ⌘M and Close ⌘W, each
    /// sent to the first responder. AppKit windows in the process (an open panel, an updater)
    /// get their editing and close keys back. In a Rune window every one of these keys still
    /// reaches focused [`El::on_physical_input`](crate::El::on_physical_input) handlers, text
    /// fields, `on_key` and shortcuts first, once, exactly as without the menu; a ⌘W or ⌘M
    /// nothing takes then closes or minimizes a window that has that title-bar button, as a
    /// click on it would (`on_close` and `keep_running` apply). Elements that consume raw keys in
    /// `on_physical_input` (VM consoles, terminals, remote desktops) can check
    /// [`Tx::key_fallback`](crate::Tx::key_fallback) and return `false` when `Some(_)` so
    /// handed-over Close/Minimize keys (including menu clicks and System Settings remaps) still
    /// reach the window. No Quit item.
    /// Existing menus and custom `MenuItem`s are kept; items go into menus of the same title.
    /// Installed once per process when the first window of an app with it starts. A regular
    /// (non-accessory) app whose menu bar is still winit's default gets these items without
    /// asking. No effect on other platforms.
    pub fn standard_menus(mut self) -> Self {
        self.standard_menus = true;
        self
    }

    /// Cap frame pacing (Hz) for motion no recent user input is steering (`0.0`, default =
    /// uncapped at the display's refresh rate; positive finite values clamp to at least `1.0` Hz,
    /// and zero, negative, or non-finite values clear the cap back to uncapped).
    ///
    /// **What counts as steered.** Any live key, pointer, mouse-wheel, touch, trackpad gesture,
    /// or file drag-and-drop event that reaches the window lifts the cap immediately on the very
    /// next display refresh. Motion stays steered at the display's full rate for 600 ms after the
    /// last input, and up to 2 s after that input while an unbroken run of presented frames
    /// started within 100 ms of the input and keeps presenting with gaps of at most 100 ms.
    /// Continuous pointer drags, wheel or trackpad scrolls, typing, and springs following a finger
    /// keep refreshing the input timestamp and never cap. Motion that starts after a pause (such
    /// as a streaming reply beginning after a wait) or continues past 2 s with no new input paces
    /// at `fps`, and when motion ends the link coasts for ~150 ms and stops with zero idle draws.
    ///
    /// **Interaction with other caps.** When multiple caps apply, the lower rate (longer frame
    /// period) wins: Low Power Mode (60 Hz on built-in ProMotion panels) always bounds both
    /// steered and ambient frames, and combining this with `App::reveal_fps` lets reveal-only
    /// tails wake on their timer at `reveal_fps` while any concurrent unsteered animation (such as
    /// timeline growth or scroll following a stream) paces at `ambient_fps`.
    ///
    /// Enforced on macOS `DisplayLink` windows today; Windows, Linux, web, overlays, and
    /// headless runs ignore it (matching [`FrameEncoded::presents_at`](crate::FrameEncoded::presents_at)).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, text};
    ///
    /// let spec = AppSpec::new("Chat", (720.0, 540.0), String::new, |s, _| text(s.as_str()).wrap());
    /// App::new(spec)
    ///     .ambient_fps(60.0)
    ///     .run();
    /// ```
    pub fn ambient_fps(mut self, fps: f32) -> Self {
        self.ambient_period = ambient_period_from_fps(fps);
        self
    }

    /// Cap frame pacing (Hz) for unsteered motion while the window is visible but unfocused
    /// (`0.0`, default = no extra unfocused cap beyond [`Self::ambient_fps`], macOS Low Power
    /// Mode, and macOS thermal pressure; positive finite values clamp to `>= 1.0` Hz, and
    /// zero, negative, or non-finite values clear the cap).
    ///
    /// Keeps streaming updates live on secondary displays without pausing them (occluded and
    /// minimized windows still stop their display link completely). Losing focus drops any
    /// prior steered window immediately so this cap applies on the next tick; live input over
    /// the unfocused window (such as trackpad scrolling) lifts the cap immediately. Composes
    /// monotonically with `ambient_fps`, Low Power Mode, and thermal pressure (lowest rate
    /// wins). Enforced on macOS `DisplayLink` windows today.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, text};
    ///
    /// let spec = AppSpec::new("Chat", (720.0, 540.0), String::new, |s, _| text(s.as_str()).wrap());
    /// App::new(spec).ambient_fps(60.0).unfocused_fps(30.0).run();
    /// ```
    pub fn unfocused_fps(mut self, fps: f32) -> Self {
        self.unfocused_period = ambient_period_from_fps(fps);
        self
    }

    /// Cap the swap chain's frame latency on macOS (`1` = 2 drawables, `2` = 3 drawables;
    /// clamped to `1..=2`, default `2`). Ignored on Windows, Linux, and the web.
    ///
    /// With two drawables a frame that runs late waits instead of overlapping the next; at
    /// 120 Hz that can show as a dropped frame during fast animation, whereas for a rarely
    /// animating window it is the right trade. Applied when the surface is created (and on
    /// GPU surface reattach) rather than changed live (changing `CAMetalLayer.maximumDrawableCount`
    /// while visible forces a synchronous reconfigure and can reallocate drawables or drop a frame).
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Panel", (488.0, 873.0), || (), |_, _| el()))
    ///     .frame_latency(1)
    ///     .run();
    /// ```
    pub fn frame_latency(mut self, frames: u32) -> Self {
        self.frame_latency = Some(frames.clamp(1, 2));
        self
    }

    /// Opt into wide-color extended-range linear sRGB output (`Rgba16Float` with
    /// `kCGColorSpaceExtendedLinearSRGB` and EDR enabled on macOS) so Display P3 colours
    /// ([`Color::p3`](crate::Color::p3), [`oklch_wide`](crate::oklch_wide)) render outside the
    /// sRGB gamut without clamping. Off by default (standard 8-bit sRGB).
    ///
    /// Wide-color surfaces blend in linear light (`srgb_blend = false`) and supersede
    /// [`MacColorSpace`](crate::MacColorSpace) on macOS. Platforms without extended-range sRGB
    /// support keep their standard sRGB surface.
    pub fn wide_color(mut self, enabled: bool) -> Self {
        self.wide_color = enabled;
        self
    }

    /// Keep the view's layout reads across launches, so the window's first frame builds the
    /// view once. A view that reads a rect ([`Cx::layout`](crate::Cx::layout), `layout_with`,
    /// `layout_size`) gets nothing in a window's first commit and runs again once layout knows
    /// it. `keep` is given what the window's first view read (its first frame's reads, as layout
    /// settled them: what the next launch's first frame reads again), once, when the window
    /// rests, closes or quits, unless they are the seed's own: save it with the window's own
    /// state, and pass it back here as `seed` at the next launch. The first view is then given
    /// those rects, and runs once when layout agrees with them. A seed for another window size
    /// or scale isn't used, and one from another state costs what no seed costs: every read is
    /// still checked against the layout. Desktop windows only.
    pub fn layout_seed(mut self, seed: Option<crate::LayoutSeed>, keep: impl FnMut(crate::LayoutSeed) + 'static) -> Self {
        self.layout_seed = seed;
        self.keep_layout = Some(Box::new(keep));
        self
    }

    /// Render on an app-owned [`Gpu`](crate::Gpu) (built via [`Gpu::try_from_wgpu`](crate::Gpu::try_from_wgpu))
    /// instead of opening a new wgpu device, so textures rendered by the app can be drawn live in
    /// a [`Compositor`](crate::Compositor) without CPU copies.
    ///
    /// Skips CPU-first startup and prewarmed-device takeover for this window. When opening a
    /// native or web surface, Rune verifies `adapter.is_surface_supported(&surface)` and returns a
    /// clear startup error if the provided adapter cannot present to that surface. Also applies to
    /// headless runs (`--snap`, `--tree`, `--script`, `--desktop`).
    pub fn with_gpu(mut self, gpu: crate::render::Gpu) -> Self {
        self.gpu = Some(gpu);
        self
    }

    /// Draw every frame of the app's window (and headless renders) through `compositor`
    /// instead of Rune's default pass (see `compose`).
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<S>) -> Self {
        self.compositor = Some(Box::new(compositor));
        self
    }

    /// The app's own counters (memory, caches, queues), shown beside the window's frame stats
    /// in a native trace's summary. Keep it cheap. For example, with the `procwatch`
    /// crate: `.dev_stats(|| procwatch::snapshot().map_or_else(String::new, |s| format!("{} MB, {} fds", s.footprint >> 20, s.fds)))`.
    pub fn dev_stats(mut self, stats: fn() -> String) -> Self {
        self.runtime.dev_stats = Some(stats);
        self
    }

    /// A storybook in this window for auditing its scenes, stories and overlays: ⌘⇧D, a bar
    /// along the bottom, or the View menu's Playground item opens it over the app. Shown in debug
    /// builds unless `RUNE_PLAYGROUND=0`; `--playground [NAME]` opens it at launch, headless
    /// too, where it otherwise never appears, so snapshots and goldens don't change.
    pub fn playground(mut self, playground: crate::Playground<S>) -> Self {
        if playground.is_enabled() && crate::playground::offered_by_env() {
            let item = crate::MenuItem::new("Playground", |_: &mut S, tx: &mut Tx| tx.toggle_playground())
                .id("rune.playground")
                .menu("View");
            let item = match playground.shortcut_key() { Some(shortcut) => item.key_equivalent(shortcut.clone()), None => item };
            self = self.menu_item(item);
        }
        self.playground = Some(playground);
        self.attach_playground = Some(crate::playground::attach::<S>);
        self
    }

    /// Controls whether [`crate::single_instance`] claims the app's id on the Linux session D-Bus
    /// and serves `org.freedesktop.Application` (default `true`).
    ///
    /// Set this to `false` when the app registers its own session-bus name or additional D-Bus
    /// interfaces (such as `org.freedesktop.FileManager1` or `org.gtk.Application`) so Rune does
    /// not claim the bus name first. Socket-based single-instance locking and argument handoff
    /// ([`App::on_open_args`], [`App::on_open_url`], [`App::on_open_files`], [`App::on_reopen`])
    /// remain active either way. No-op outside Linux with the `dbus` feature enabled.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// let spec = AppSpec::new("Files", (720.0, 480.0), || (), |_, _| el());
    /// let _app = App::new(spec).single_instance_dbus(false);
    /// ```
    pub fn single_instance_dbus(mut self, enabled: bool) -> Self {
        self.single_instance_dbus = enabled;
        self
    }
}
