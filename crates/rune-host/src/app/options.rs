//! Window, rendering, pacing, input, and platform option builders on [`App`].

mod gpu;
mod window_policy;

use super::*;

macro_rules! app_setters {
    (@set $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = $a; self } )*
    };
    (@opt $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = Some($a); self } )*
    };
    (@opt_hook $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+ ; $hook:path; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { $hook(); self.$($f).+ = Some($a); self } )*
    };
    (@flag $( $(#[$m:meta])* $fn:ident => $($f:ident).+ $(, $hook:path)?; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self) -> Self { $( $hook(); )? self.$($f).+ = true; self } )*
    };
    (@box $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = Some(Box::new($a)); self } )*
    };
    (@rc $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = Some(std::rc::Rc::new($a)); self } )*
    };
    (@panic_rc $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $f:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            pub fn $fn(mut self, $a: $T) -> Self {
                self.runtime.recover_panics = true;
                self.runtime.$f = Some(std::rc::Rc::new($a));
                self
            }
        )*
    };
    (@map $( $(#[$m:meta])* $fn:ident ($a:ident : $T:ty) => $($f:ident).+ = $val:expr; )*) => {
        $( $(#[$m])* #[inline] pub fn $fn(mut self, $a: $T) -> Self { self.$($f).+ = $val; self } )*
    };
}
pub(super) use app_setters;

impl<S: 'static> App<S> {
    app_setters! { @set
        /// Composite this window's translucent fills, blurs, shadows, images, video and text in
        /// sRGB (gamma) space instead of linear light, matching CSS and Core Animation over dark
        /// backgrounds, as CoreText does. On by default. With a `Compositor`, `Frame::srgb_blend`
        /// says which encoding its passes must match.
        srgb_blend(enabled: bool) => runtime.srgb_blend;
        /// Apply subtle, element-local triangular-PDF dithering to gradients, soft shadows, and
        /// isolated layers containing them (or blurs) when rendering to 8-bit targets, eliminating
        /// visible banding on both the CPU and GPU renderers. On by default; always off on
        /// floating-point and 10-bit targets such as `Rgba16Float`. Pass `false` for pixel-exact
        /// undithered output (for example in screenshot tests).
        dither(enabled: bool) => runtime.dither;
        /// Opts this window into retaining a full-window `"last frame"` partial-damage texture
        /// above Apple Silicon's default `8 MiB` cap (default `false`).
        ///
        /// Useful for large Retina windows with continuous small-area updates (such as a moving
        /// playback head) where spending the extra framebuffer memory avoids redrawing the whole
        /// scene every frame. Leaves other adapter policies unchanged, still releases on idle rest
        /// and sustained whole-frame bursts, and remains overridden by `RUNE_WHOLE_FRAMES=1` and
        /// adapter correctness guards (Windows 10 `< 19041`, DX12 WARP, legacy Intel DX12).
        retain_large_damage(enabled: bool) => retain_large_damage;
        /// Tab and Shift-Tab visit every focusable control, buttons included, whatever the system's
        /// keyboard navigation setting. Off (the default), Tab follows macOS: with Keyboard
        /// navigation off it visits only text fields and lists (and Option-Tab every control, with
        /// [`Cx::option_tab`](crate::Cx::option_tab)).
        tab_visits_controls(on: bool) => runtime.tab_visits_controls;
        /// Built-in text drag-and-drop for `text_input` fields across windows: dragging a selection
        /// out and dropping plain text in. On by default (`true`); override per window with
        /// [`WindowOptions::text_drag_and_drop`](crate::WindowOptions::text_drag_and_drop). When
        /// `false`, text fields neither start selection drags nor accept built-in plain-text drops
        /// and no longer count as drop targets or drag sources, so Rune binds no Wayland
        /// `wl_data_device` for them (explicit `on_drop_files`, `on_drop_text`, `on_file_drag`,
        /// and `drag_out` handlers still apply).
        text_drag_and_drop(on: bool) => runtime.text_drag_and_drop;
        /// Controls CPU-first startup and GPU handover for this app's window ([`crate::CpuFirst`]).
        ///
        /// Defaults to [`crate::CpuFirst::Auto`], which opens opaque Windows/Linux windows and
        /// full-window web pages on `CpuPainter` before handing over to the GPU in the background
        /// (staying on `CpuPainter` at idle when only software GPU adapters exist).
        /// [`crate::CpuFirst::Gpu`] also opens on `CpuPainter` first, then hands over to a hardware
        /// GPU once ready in the background (or browser WebGPU/WebGL2 on full-window web pages); on
        /// Windows and Linux without `WGPU_ADAPTER_NAME`, software adapters (WARP, lavapipe,
        /// llvmpipe) defer at idle like [`crate::CpuFirst::Auto`] unless a frame requires the GPU.
        /// [`crate::CpuFirst::Only`] keeps opaque windows on `CpuPainter` without starting
        /// background GPU handover on idle (on Windows and Linux, a frame that hits a GPU-only
        /// feature still triggers GPU handover so it can render; on web full-window pages, inline
        /// `App::canvas_id` canvases, and web islands, stays on the 2D canvas without requesting
        /// WebGPU/WebGL2). [`crate::CpuFirst::Off`] skips CPU-first startup and opens directly on
        /// the GPU without falling back to the CPU renderer. Transparent windows open on the GPU on
        /// Windows and Linux; under `Auto`, `Gpu`, or `Only` (automatic adapter selection), Windows
        /// recreates without `WS_EX_NOREDIRECTIONBITMAP` on `CpuPainter` with DWM alpha if GPU
        /// startup or recovery fails (except launchers/`composition_topmost`), and Linux falls back
        /// to `CpuPainter` with alpha (or 24-bit X11). On macOS, opens on `CpuPainter` when no Metal
        /// device exists (under `Auto` or `Gpu`) or under `CpuFirst::Only`. Inline web canvases
        /// and islands under `Auto`/`Gpu`/`Off`, `App::web_document` pages, iOS, and headless runs
        /// start on the GPU.
        ///
        /// `RUNE_CPU_FIRST` (or `globalThis.RUNE_CPU_FIRST` on web) overrides this setting without a
        /// rebuild (`0`/`off`, `only`, `auto`, `gpu`/`prefer-gpu`), matching `RUNE_GPU_BACKEND`.
        ///
        /// Requires the default-on `cpu-boot` Cargo feature on `rune`. Without `cpu-boot`, windows
        /// open directly on the GPU, and explicitly requesting CPU-first rendering emits a
        /// once-per-process warning (default `Auto` with no env override and resolved `Off` stay
        /// silent).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, CpuFirst, el};
        ///
        /// App::new(AppSpec::new("Plan", (960.0, 640.0), || (), |_, _| el()))
        ///     .cpu_first(CpuFirst::Only)
        ///     .run();
        /// ```
        cpu_first(mode: crate::CpuFirst) => cpu_first;
        /// Opt into wide-color extended-range linear sRGB output (`Rgba16Float` with
        /// `kCGColorSpaceExtendedLinearSRGB` and EDR enabled on macOS) so Display P3 colours
        /// ([`Color::p3`](crate::Color::p3), [`oklch_wide`](crate::oklch_wide)) render outside the
        /// sRGB gamut without clamping. Off by default (standard 8-bit sRGB).
        ///
        /// Blends in linear light (`srgb_blend = false`) by default—call [`Self::wide_color_blend`]
        /// with [`WideColorBlend::Srgb`](crate::WideColorBlend::Srgb) for gamma blending—and supersedes
        /// [`MacColorSpace`](crate::MacColorSpace) on macOS. Unsupported platforms stay on 8-bit sRGB.
        wide_color(enabled: bool) => wide_color;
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
        single_instance_dbus(enabled: bool) => single_instance_dbus;
        /// How long this window stays idle after presenting a frame before giving back unused
        /// renderer and runtime caches (default `2 s`).
        ///
        /// Increase this on surfaces that redraw on a multi-second cadence (for example every
        /// 3–5 s) so Rune does not wake between redraws to tear down and reallocate warm caches
        /// on every cycle. Under OS low-memory pressure, idle rest still clamps to at most `1 s`,
        /// sustained active drawing still trims every `30 s`, and hiding, minimizing, or full
        /// occlusion still gives back everything immediately.
        ///
        /// ```no_run
        /// use std::time::Duration;
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Status", (320.0, 200.0), || (), |_, _| el()))
        ///     .rest_after(Duration::from_secs(10))
        ///     .run();
        /// ```
        rest_after(after: std::time::Duration) => rest_after;
    }

    app_setters! { @opt_hook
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
        on_key_capture(f: fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool) => runtime.on_key_capture; rune_core::render_used::mark_layer_isolation;
    }

    app_setters! { @opt
        /// Sets the maximum bytes of offscreen GPU layer textures this window retains between
        /// frames for [`El::cache`](crate::El::cache) subtrees, forwarding to
        /// `Renderer::set_cache_budget`.
        ///
        /// Unset by default, keeping the renderer's format-scaled default (`16 MiB` on 8-bit SDR
        /// targets and `32 MiB` on `Rgba16Float` HDR/10-bit targets; `14 MiB` and `28 MiB` on
        /// `wasm32`). A cached subtree that exceeds the budget is redrawn inline; a full-window
        /// backdrop needs `width * height * 4` bytes in device pixels (`8` on `Rgba16Float`).
        /// Passing `0` disables retaining cached layer targets between frames; target-count and
        /// per-target dimension caps still apply for large values. Applied on native GPU windows,
        /// overlays, and `HeadlessStepper`.
        layer_cache_budget(bytes: u64) => layer_cache_budget;
        /// Render on an app-owned [`Gpu`](crate::Gpu) (built via [`Gpu::try_from_wgpu`](crate::Gpu::try_from_wgpu))
        /// instead of opening a new wgpu device, so textures rendered by the app can be drawn live in
        /// a [`Compositor`](crate::Compositor) without CPU copies.
        ///
        /// Skips CPU-first startup and prewarmed-device takeover for this window. When opening a
        /// native or web surface, Rune verifies `adapter.is_surface_supported(&surface)` and returns a
        /// clear startup error if the provided adapter cannot present to that surface. Also applies to
        /// headless runs (`--snap`, `--tree`, `--script`, `--desktop`).
        with_gpu(gpu: crate::render::Gpu) => gpu;
        /// The app's own counters (memory, caches, queues), shown beside the window's frame stats
        /// in a native trace's summary. Keep it cheap. For example, with the `procwatch`
        /// crate: `.dev_stats(|| procwatch::snapshot().map_or_else(String::new, |s| format!("{} MB, {} fds", s.footprint >> 20, s.fds)))`.
        dev_stats(stats: fn() -> String) => runtime.dev_stats;
    }

    app_setters! { @flag
        /// Send modifier keys pressed and released on their own (`Key::Modifier`, with the side)
        /// to `on_key` and the focused input's key handler, for hold-to-talk on Fn or Right Option,
        /// or a Shift or Alt tap. [`Tx::key_inferred`](crate::Tx::key_inferred) marks releases
        /// inferred from a modifier-state change or focus loss rather than a physical key-up, so
        /// tap handlers can ignore them. Off by default, since handlers written without it may act
        /// on any key.
        modifier_keys => runtime.modifier_keys;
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
        media_keys => runtime.media_keys;
    }

    /// Draw every frame of the app's window (and headless renders) through `compositor`
    /// instead of Rune's default pass (see `compose`).
    #[inline]
    pub fn compositor(mut self, compositor: impl crate::compose::Compositor<S>) -> Self {
        crate::gpu::register_wgsl_compiler();
        self.compositor = Some(Box::new(compositor));
        self
    }

    /// Draw every frame of the app's window (and headless renders) through a state-free
    /// [`EffectCompositor`](crate::compose::EffectCompositor) instead of Rune's default pass.
    ///
    /// Unlike [`Self::compositor`], [`EffectCompositor`](crate::compose::EffectCompositor) is not
    /// generic over the app state `S`, so a lazily loaded GPU effect or lighting chunk can return
    /// `Box<dyn EffectCompositor>` behind a plain function pointer.
    pub fn effect_compositor(self, compositor: impl crate::compose::EffectCompositor) -> Self {
        self.compositor(crate::compose::StatelessCompositor::new(compositor))
    }

    app_setters! { @map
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
        max_native_materials(max: usize) => runtime.max_native_materials = rune_el::runtime_pods::system_material::clamp_max_native_materials(max);
        /// Controls when multi-pass blur effects (`El::blur`, `El::live_blur`, `El::backdrop_blur`,
        /// `Transition::blur`, `Transition::blur_replace`, and `ScrollFade::blur`) are emitted
        /// (defaults to [`BlurPolicy::Always`](crate::BlurPolicy::Always)).
        ///
        /// Pass [`BlurPolicy::Auto`](crate::BlurPolicy::Auto) to disable blur automatically on CPU
        /// rendering, software GPU tiers, WebGL2/GL, and OS Reduce Transparency while keeping
        /// native hardware GPU backends and WebGPU enabled, or
        /// [`BlurPolicy::Disabled`](crate::BlurPolicy::Disabled) to turn blur off unconditionally.
        /// Override per window with
        /// [`WindowOptions::blur_policy`](crate::WindowOptions::blur_policy), and query the
        /// resolved state inside views via [`Cx::blur_allowed`](crate::Cx::blur_allowed).
        blur_policy(policy: crate::BlurPolicy) => runtime.blur_policy = policy;
        /// Controls how `El::backdrop_blur` groups sibling blurred elements in the same render pass
        /// into a shared backdrop snapshot (defaults to
        /// [`BackdropBlurBatching::Exact`](crate::BackdropBlurBatching::Exact)).
        ///
        /// Pass [`BackdropBlurBatching::Auto`](crate::BackdropBlurBatching::Auto) to coalesce
        /// side-by-side glass elements on mobile tile-based GPUs while keeping exact `3σ + 2` reach
        /// splitting elsewhere, or
        /// [`BackdropBlurBatching::ElementBounds`](crate::BackdropBlurBatching::ElementBounds) to
        /// opt in on every GPU. Directly overlapping glass and draws beneath a blurred element
        /// always stay in separate batches. Override per window with
        /// [`WindowOptions::backdrop_blur_batching`](crate::WindowOptions::backdrop_blur_batching).
        backdrop_blur_batching(policy: crate::BackdropBlurBatching) => runtime.backdrop_blur_batching = policy;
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
        reveal_fps(fps: f32) => runtime.reveal_fps = RuntimeConfig::<S>::normalize_reveal_fps(fps);
        /// Cap the swap chain's frame latency on macOS, iOS, Windows, and desktop Unix/Linux
        /// (`1` = 2 drawables / swapchain buffers, `2` = 3; clamped to `1..=2`; steady default `2`
        /// across all refresh rates, with explicit `.frame_latency(1)` opt-in for auxiliary or
        /// rarely-presenting surfaces). On Apple platforms (`CAMetalLayer` on macOS and iOS),
        /// `.frame_latency(1)` sets `maximumDrawableCount = 2` instead of `3`, saving one
        /// full-resolution drawable (~12 MB at 3× on iOS) and persisting across resize, scale or
        /// orientation changes, foreground resume, and surface reattach. On Wayland
        /// frame-callback-paced surfaces with vsync enabled, explicit `.frame_latency(1)` also
        /// pairs with `PresentMode::Fifo` instead of `Mailbox` so Vulkan drivers keep the minimum
        /// swapchain image count. Ignored on Android and the web.
        ///
        /// On Apple `CAMetalLayer` (iOS and macOS), `.frame_latency(1)` configures double-buffering
        /// (`maximumDrawableCount = 2`). Under sustained drawable contention during continuous
        /// animation or scrolling, Core Animation holds the front drawable across display scanout
        /// past the next vsync boundary, which can halve presentation rate (for example, 60 Hz on a
        /// 120 Hz ProMotion display or 30 Hz on 60 Hz). Keep `.frame_latency(2)` (the default, 3
        /// drawables) for smooth continuous animation or scrolling, and reserve `.frame_latency(1)`
        /// for static or rarely-animating surfaces.
        /// Applied when the surface is created (and on GPU surface reattach) rather than changed
        /// live (changing `CAMetalLayer.maximumDrawableCount` while visible forces a synchronous
        /// reconfigure and can reallocate drawables or drop a frame).
        ///
        /// ```no_run
        /// use rune::{App, AppSpec, el};
        ///
        /// App::new(AppSpec::new("Panel", (488.0, 873.0), || (), |_, _| el()))
        ///     .frame_latency(1)
        ///     .run();
        /// ```
        frame_latency(frames: u32) => frame_latency = Some(frames.clamp(1, 2));
    }

    /// How this app's windows and overlays rasterise and place glyphs (see [`crate::FontSmoothing`]):
    /// `On` by default on macOS and in a Mac's browser, `WindfoilChromium` elsewhere.
    /// `OverlaySpec::font_smoothing` overrides it per overlay, and
    /// `Tx::set_font_smoothing` switches it while running.
    #[inline]
    pub fn font_smoothing(mut self, mode: crate::FontSmoothing) -> Self {
        self.runtime.font_smoothing = mode;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_font_smoothing(&mut self.overlays, mode);
        self
    }

    /// Optional numeric overrides (dilation weight, coverage gamma, and DirectWrite contrast)
    /// layered on top of this app's [`FontSmoothing`](crate::FontSmoothing) mode (see
    /// [`TextTuning`](crate::text::TextTuning)). `Tx::set_text_tuning` adjusts them at run time.
    #[inline]
    pub fn text_tuning(mut self, tuning: crate::text::TextTuning) -> Self {
        self.runtime.text_tuning = tuning;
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
    #[inline]
    pub fn emoji_family(mut self, family: impl Into<String>) -> Self {
        set_emoji_family_slot(&mut self.runtime.emoji_family, family.into());
        self
    }

    /// Registers a per-script fallback font family (or comma-separated CSS family list) for ISO
    /// 15924 `script` (such as `*b"Hebr"`, `*b"Arab"`, `*b"Deva"`, `*b"Hani"`, `*b"Grek"`, or
    /// `*b"Zmth"`).
    ///
    /// Registered script fallback families are tried **after** a run's own families and **before**
    /// monospace-script, symbol, math, and OS system fallbacks, so Latin/body text stays on the
    /// primary font. Repeated calls for the same script append deduplicated families in order.
    #[inline]
    pub fn script_fallback(mut self, script: impl Into<crate::ScriptTag>, family: impl AsRef<str>) -> Self {
        insert_script_fallback(&mut self.runtime.script_fallbacks, script.into(), family.as_ref());
        self
    }

    /// Registers multiple `(script, family)` fallback entries (see [`Self::script_fallback`]).
    pub fn script_fallbacks<T, F>(mut self, entries: impl IntoIterator<Item = (T, F)>) -> Self
    where
        T: Into<crate::ScriptTag>,
        F: AsRef<str>,
    {
        for (script, family) in entries { self = self.script_fallback(script, family); }
        self
    }

    /// Registers default OpenType features (CSS `font-feature-settings`, for example
    /// `"'ss05' 1, 'zero' 1"`) for `family` at launch.
    ///
    /// Features apply **only** to runs shaped with a face of `family`, layered under explicit
    /// `TextStyle::features`, `El::font_features`, and `SpanStyle` features, so stylistic sets
    /// never leak onto fallback fonts or a user-selected system font. Passing an empty string
    /// clears any earlier launch default for `family`. Switch or clear at runtime with
    /// [`Tx::set_family_features`] or
    /// [`Runtime::set_family_features`](crate::Runtime::set_family_features).
    #[inline]
    pub fn family_features(mut self, family: impl AsRef<str>, css: impl AsRef<str>) -> Self {
        let css = css.as_ref();
        set_family_features_css(&mut self.runtime.family_features, family.as_ref(), css);
        self
    }

    /// Registers default OpenType `(tag, value)` features for `family` at launch (see
    /// [`Self::family_features`]).
    #[inline]
    pub fn family_feature_list(
        mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> Self {
        if let Some(key) = crate::text::normalize_family_feature_key(family.as_ref()) {
            let feats = crate::text::normalize_feature_list(features);
            apply_family_features_slot(&mut self.runtime.family_features, key, feats);
        }
        self
    }

    /// Registers a per-family size adjustment multiplier (CSS `@font-face { size-adjust }`) for
    /// `family` at launch.
    ///
    /// Glyphs from `family` (including the colour emoji font) draw and advance at `factor` × the
    /// run's font size while the line box keeps the run's own metrics. Passing `1.0`, a
    /// non-positive, or a non-finite value clears any earlier launch adjustment for `family`.
    /// Switch or clear at runtime with [`Tx::set_family_size_adjust`] or
    /// [`Runtime::set_family_size_adjust`](crate::Runtime::set_family_size_adjust).
    #[inline]
    pub fn family_size_adjust(mut self, family: impl AsRef<str>, factor: f32) -> Self {
        set_family_size_adjust_slot(&mut self.runtime.family_size_adjust, family.as_ref(), factor);
        self
    }

    /// Registers font bytes (TTF, OTF, TTC, WOFF2, or variable font) with a
    /// [`FontFace`](crate::text::FontFace) descriptor (such as CSS `@font-face { unicode-range }`)
    /// on both native and web. Faces with non-empty Unicode ranges register additively so multiple
    /// builds or subsets of one family split code points by range regardless of registration order.
    pub fn add_font_with(
        self,
        bytes: impl Into<std::sync::Arc<[u8]>>,
        face: crate::text::FontFace,
    ) -> Self {
        let _ = crate::text::add_font_with(bytes, face);
        self
    }

    /// Zero-copy static-slice counterpart of [`Self::add_font_with`].
    pub fn add_static_font_with(self, bytes: &'static [u8], face: crate::text::FontFace) -> Self {
        let _ = crate::text::add_static_font_with(bytes, face);
        self
    }

    /// Defers static embedded Private Use Area (PUA) font slices (such as Nerd Font icon faces)
    /// until text shaping first encounters a PUA codepoint (`U+E000..=U+F8FF`,
    /// `U+F0000..=U+FFFFD`, or `U+100000..=U+10FFFD`).
    ///
    /// Keeps deferred slices completely unloaded (zero collection metadata and zero heap copies)
    /// while no PUA glyph is shaped, then materializes them synchronously via zero-copy
    /// [`crate::text::add_static_font`] before Parley shapes the first PUA run so frame 1 draws
    /// without `.notdef`.
    pub fn lazy_pua_fonts(mut self, fonts: &'static [&'static [u8]]) -> Self {
        if !fonts.is_empty() {
            self.runtime.lazy_pua_fonts.push(fonts);
        }
        self
    }

    /// Names the optional effect GPU pipelines this app's windows and overlays compile in the
    /// background before their first use ([`PrewarmEffects`](crate::PrewarmEffects)): isolated
    /// layers (`Rgba16Float`), `Blend::PlusLighter`, Gaussian layer blur, and
    /// `El::backdrop_blur`. `true` names all four.
    ///
    /// Defaults to none on native, so an app pays no background pipeline-compile CPU, driver
    /// memory, or worker thread for effects it never draws. Name the effects the app does draw so
    /// the first frame that shows one (a frosted button fading in mid-scroll) does not stall:
    /// they compile off-thread once the window rests, or asynchronously after WebGPU core
    /// handover on `wasm32` (which defaults to `ISOLATION | BACKDROP_BLUR | LAYER_BLUR` unless
    /// configured here, including `prewarm_effects(false)` to opt out).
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
    #[inline]
    pub fn prewarm_effects(mut self, effects: impl Into<crate::PrewarmEffects>) -> Self {
        let effects = effects.into();
        if !effects.is_empty() {
            mark_prewarm_effects(effects);
        }
        self.prewarm_effects = effects;
        self.prewarm_effects_explicit = true;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_prewarm_effects(&mut self.overlays, effects);
        self
    }

    /// Registers custom [`ShaderSpec`](crate::ShaderSpec)s to compile on a background thread once
    /// the first frame completes (alongside [`Self::prewarm_effects`]), so their pipelines are
    /// already cached before first display on this window and any overlays that inherit from it.
    ///
    /// Deduplicates by [`ShaderSpec::content_hash`](crate::ShaderSpec::content_hash) up to the
    /// renderer's shader pipeline cache capacity. Overlays that set their own
    /// [`OverlaySpec::prewarm_shaders`](crate::OverlaySpec::prewarm_shaders) keep their explicit
    /// list instead of inheriting. Ignored on `wasm32`.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, ShaderSpec, el};
    ///
    /// let reveal = ShaderSpec::new(
    ///     "@fragment fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> { return rune_sample(in.uv) * rune_param(0u); }",
    /// );
    /// App::new(AppSpec::new("Reveal", (640.0, 480.0), || (), |_, _| el()))
    ///     .prewarm_shaders([reveal])
    ///     .run();
    /// ```
    pub fn prewarm_shaders(mut self, specs: impl IntoIterator<Item = crate::ShaderSpec>) -> Self {
        crate::runtime::hooks::register_shader();
        self.set_prewarm_shaders_inner(rune_render_core::element_shader::dedup_prewarm_specs(specs));
        self
    }

    #[inline]
    fn set_prewarm_shaders_inner(&mut self, specs: Vec<crate::ShaderSpec>) {
        self.prewarm_shaders = specs;
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        inherit_overlays_prewarm_shaders(&mut self.overlays, &self.prewarm_shaders);
    }

    /// Sets an explicit idle-worker floor for Rune's shared native task pool (disabling default
    /// deep-idle hibernation).
    ///
    /// By default (when this method is not called), up to `2` workers stay warm past the 10 s
    /// overflow linger across bursts and hibernate back to `0` threads after 60 s with zero tasks,
    /// returning committed stack pages and thread-local scratch to the OS; the next
    /// [`crate::task::spawn`] lazily respawns a worker.
    ///
    /// Applies process-wide from here on, including to idle workers already waiting in the pool.
    /// Passing `0` lets every worker retire ten seconds after its last task (running
    /// [`crate::task::on_idle`] on its way out whenever it ran work since its last tidy); passing
    /// `keep > 0` (including `.task_pool_keep_threads(2)`) pins up to `keep` idle workers
    /// indefinitely without 60 s hibernation. Ignored on the web.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// App::new(AppSpec::new("Launcher", (640.0, 480.0), || (), |_, _| el()))
    ///     .task_pool_keep_threads(0)
    ///     .run();
    /// ```
    pub fn task_pool_keep_threads(self, keep: usize) -> Self { crate::task::set_keep_threads(keep); self }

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

    /// A storybook in this window for auditing its scenes, stories and overlays: ⌘⇧D, a bar
    /// along the bottom, or the View menu's Playground item opens it over the app. Shown in debug
    /// builds unless `RUNE_PLAYGROUND=0`; `--playground [NAME]` opens it at launch, headless
    /// too, where it otherwise never appears, so snapshots and goldens don't change.
    #[cfg(any(feature = "devtools", test, feature = "test-hooks"))]
    pub fn playground(mut self, playground: impl Into<super::tooling_hooks::ErasedPlayground<S>>) -> Self {
        let playground: super::tooling_hooks::ErasedPlayground<S> = playground.into();
        if playground.is_enabled() && super::tooling_hooks::playground_offered_by_env() {
            let weak = Arc::downgrade(&self.shared);
            let fire = Arc::new(move |check: Box<dyn FnOnce() -> bool + Send>| {
                if let Some(shared) = weak.upgrade() {
                    AppHandle { shared }.update(move |_, tx| { if check() { tx.animated(); tx.toggle_playground(); } });
                }
            });
            super::shell_hooks::menu_push_playground(&self.shared.menus, playground.shortcut_key().cloned(), fire);
        }
        self.attach_playground = Some(playground.attach_fn());
        self.playground = Some(playground);
        self
    }

    #[cfg(all(debug_assertions, feature = "json", not(any(feature = "devtools", test, feature = "test-hooks"))))]
    #[doc(hidden)]
    pub fn playground(self, playground: impl Into<super::tooling_hooks::ErasedPlayground<S>>) -> Self {
        let playground: super::tooling_hooks::ErasedPlayground<S> = playground.into();
        playground.into_never()
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_font_smoothing(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    mode: crate::FontSmoothing,
) {
    for overlay in overlays {
        overlay.inherit_font_smoothing(mode);
    }
}

#[inline(never)]
fn set_emoji_family_slot(slot: &mut Option<String>, family: String) {
    *slot = crate::text::normalize_emoji_family(Some(&family));
}

#[inline(never)]
fn insert_script_fallback(
    map: &mut crate::text::ScriptFallbackMap,
    script: crate::ScriptTag,
    family: &str,
) {
    let key = script.as_bytes();
    let names = crate::text::parse_script_families(family);
    if !names.is_empty() {
        let slot = map.entry(key).or_default();
        for name in names {
            if !slot.contains(&name) {
                slot.push(name);
            }
        }
    }
}

#[inline(never)]
fn set_family_features_css(
    map: &mut crate::text::FamilyFeatureMap,
    family: &str,
    css: &str,
) {
    let feats = crate::text::parse_css_features(css);
    if let Some(key) = crate::text::normalize_family_feature_key(family) {
        apply_family_features_slot(map, key, feats);
    }
}

#[inline(never)]
fn apply_family_features_slot(
    map: &mut crate::text::FamilyFeatureMap,
    key: String,
    feats: Vec<([u8; 4], u16)>,
) {
    if feats.is_empty() {
        map.remove(&key);
    } else {
        map.insert(key, feats);
    }
}

#[inline(never)]
fn set_family_size_adjust_slot(
    map: &mut crate::text::FamilySizeAdjustMap,
    family: &str,
    factor: f32,
) {
    if let Some(key) = crate::text::normalize_family_feature_key(family) {
        match crate::text::normalize_family_size_adjust(factor) {
            Some(val) => { map.insert(key, val); }
            None => { map.remove(&key); }
        }
    }
}

/// Sets the `rune_core::render_used` latches matching
/// `rune_render_core::effect_warm::register_for_effects` so `effect_warm`, `backdrop_blur`, and
/// `layers` hooks initialize lazily on first use.
#[inline]
fn mark_prewarm_effects(effects: crate::PrewarmEffects) {
    rune_core::render_used::mark_effect_warm();
    if effects.contains(crate::PrewarmEffects::BACKDROP_BLUR) {
        rune_core::render_used::mark_backdrop_blur();
    }
    let layer = effects.without(crate::PrewarmEffects::BACKDROP_BLUR);
    if !layer.is_empty() {
        let shader_layer = layer
            .without(crate::PrewarmEffects::ISOLATION)
            .without(crate::PrewarmEffects::PLUS_LIGHTER)
            .without(crate::PrewarmEffects::BLEND_MODES);
        if shader_layer.is_empty() {
            rune_core::render_used::mark_layer_isolation();
        } else {
            rune_core::render_used::mark_layer_effects();
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_prewarm_effects(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    effects: crate::PrewarmEffects,
) {
    for overlay in overlays {
        overlay.set_prewarm_effects(effects);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline(never)]
fn inherit_overlays_prewarm_shaders(
    overlays: &mut [Box<dyn crate::overlay::PendingOverlay>],
    specs: &[crate::ShaderSpec],
) {
    for overlay in overlays {
        overlay.inherit_prewarm_shaders(specs);
    }
}
