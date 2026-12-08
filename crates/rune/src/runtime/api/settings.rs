//! System settings, fonts, blend, materials and appearance forwarders on `Runtime`.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// The key of the window hosting this runtime, matching [`Cx::window_key`] and
    /// [`Tx::window_key`]. Returns `None` for a standalone headless `Runtime` unless set with
    /// [`Self::set_window_key`].
    #[inline(always)]
    pub fn window_key(&self) -> Option<&str> { self.core().window_key() }

    /// Sets what [`Cx::window_key`] and [`Tx::window_key`] report in headless tests, marking the
    /// view and its memos dirty when it changes.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().key(cx.window_key().unwrap_or("none"))
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_window_key(Some("panel-1"));
    /// rt.frame(0.0);
    /// assert!(rt.find("panel-1").is_some());
    /// ```
    #[inline(always)]
    pub fn set_window_key(&mut self, key: Option<&str>) { self.core_mut().set_window_key(key); }

    /// Sets the host dark-mode preference reflected in [`Self::env`] and
    /// [`Cx::system_dark`](crate::Cx::system_dark), marking the view dirty when it changes.
    #[inline(always)]
    pub fn set_system_dark(&mut self, dark: bool) { self.core_mut().set_system_dark(dark); }

    #[inline(always)]
    pub fn set_titlebar_inset(&mut self, points: f32) { self.core_mut().set_titlebar_inset(points); }

    /// Sets what [`Cx::decoration_mode`], [`Cx::tiled_edges`], and [`Cx::window_actions`] report,
    /// marking the view dirty when it changes and the last committed view read any of them.
    ///
    /// ```
    /// # use rune::{Cx, DecorationMode, El, Env, Runtime, WindowManagerState, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().w(if cx.decoration_mode() == DecorationMode::Client { 100.0 } else { 50.0 })
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_window_manager_state(WindowManagerState::default().with_decoration_mode(DecorationMode::Client));
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_window_manager_state(&mut self, state: crate::WindowManagerState) {
        self.core_mut().set_window_manager_state(state);
    }

    /// Sets what [`Cx::is_maximized`] and [`Tx::window_maximized`] report, marking the view dirty when it changes.
    ///
    /// Native windows update this from confirmed OS window state on create, resize, scale change,
    /// and focus. Headless runs default to `false`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().w(if cx.is_maximized() { 100.0 } else { 50.0 })
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_maximized(true);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_maximized(&mut self, maximized: bool) { self.core_mut().set_maximized(maximized); }

    /// Sets what [`Cx::is_full_screen`] reports, marking the view dirty when it changes.
    ///
    /// Native macOS windows flip this at the start of the Space transition
    /// (`NSWindowWillEnterFullScreenNotification` / `NSWindowWillExitFullScreenNotification`) and
    /// reconcile on completion or failure; Windows and Linux update from confirmed OS window state
    /// on create, resize, scale change, and focus. Web and headless runs default to `false`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     el().w(if cx.is_full_screen() { 100.0 } else { 50.0 })
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_full_screen(true);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_full_screen(&mut self, full_screen: bool) { self.core_mut().set_full_screen(full_screen); }

    /// Sets what [`Cx::window_backdrop`] reports for headless tests, marking the view and its
    /// memos dirty when it changes.
    ///
    /// Native windows and overlays update this only when the OS confirms an active backdrop
    /// (Windows 11 Build 22621+ `DWMWA_SYSTEMBACKDROP_TYPE`). Headless runs default to
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None).
    ///
    /// ```
    /// # use rune::{Color, Cx, El, Env, Runtime, WindowBackdrop, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let bg = if cx.window_backdrop().is_active() { Color::TRANSPARENT } else { Color::BLACK };
    ///     el().w_full().h_full().fill(bg)
    /// }
    /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
    /// rt.set_window_backdrop(WindowBackdrop::Mica);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_window_backdrop(&mut self, backdrop: crate::WindowBackdrop) { self.core_mut().set_window_backdrop(backdrop); }

    /// Sets what [`Cx::window_backdrop_supported`] reports for `backdrop` in headless tests,
    /// marking the view and its memos dirty when it changes.
    ///
    /// [`WindowBackdrop::None`](crate::WindowBackdrop::None) is always reported supported and
    /// ignores calls to this setter. Headless runs default to `false` for all non-`None`
    /// variants.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, WindowBackdrop, el};
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), cx: &mut Cx<()>| {
    ///         let _ = cx.window_backdrop_supported(WindowBackdrop::Blur);
    ///         el()
    ///     },
    ///     (200.0, 100.0),
    ///     Env::default(),
    /// );
    /// rt.set_window_backdrop_supported(WindowBackdrop::Blur, true);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_window_backdrop_supported(&mut self, backdrop: crate::WindowBackdrop, supported: bool) {
        self.core_mut().set_window_backdrop_supported(backdrop, supported);
    }

    /// Sets what [`Cx::renderer_kind`] reports for headless tests, marking the view and its
    /// memos dirty when it changes. Defaults to [`RendererKind::Gpu`](crate::RendererKind::Gpu).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, RendererKind, Runtime, el};
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), cx: &mut Cx<()>| if cx.renderer_kind().is_cpu() { el() } else { el().blur(8.0) },
    ///     (200.0, 100.0),
    ///     Env::default(),
    /// );
    /// rt.set_renderer_kind(RendererKind::Cpu);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_renderer_kind(&mut self, kind: crate::RendererKind) {
        self.core_mut().set_renderer_kind(kind);
    }

    #[inline(always)]
    pub(crate) fn system_accent(&self) -> crate::SystemAccent { self.core().system_accent() }

    #[inline(always)]
    pub fn set_system_accent(&mut self, accent: crate::SystemAccent) { self.core_mut().set_system_accent(accent); }

    #[inline(always)]
    pub fn set_full_keyboard_access(&mut self, on: bool) { self.core_mut().set_full_keyboard_access(on); }

    #[inline(always)]
    pub fn set_tab_visits_controls(&mut self, on: bool) { self.core_mut().set_tab_visits_controls(on); }

    /// Overrides whether menu access-key underline cues are always shown (matching Windows'
    /// `SPI_GETKEYBOARDCUES` setting). Headless runtimes default to `false`.
    #[inline(always)]
    pub fn set_keyboard_cues(&mut self, always_show: bool) { self.core_mut().set_keyboard_cues(always_show); }

    /// Whether menu access-key underline cues are currently visible on this window.
    #[inline(always)]
    pub fn keyboard_cues(&self) -> bool { self.core().keyboard_cues() }

    /// Whether pop-up and text-field menus route to
    /// [`App::on_popup_menu`](crate::App::on_popup_menu) /
    /// [`App::on_field_menu`](crate::App::on_field_menu) on macOS and Windows too (default `false`).
    #[inline(always)]
    pub fn in_window_popup_menus(&self) -> bool { self.core().in_window_popup_menus() }

    /// Configures [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) on this runtime.
    #[inline(always)]
    pub fn set_in_window_popup_menus(&mut self, enabled: bool) { self.core_mut().set_in_window_popup_menus(enabled); }

    /// Sets [`App::on_popup_menu`](crate::App::on_popup_menu) on this runtime, for hosts that build
    /// it without an `App` (such as an embedded `LayerHost` drawing pop-up menus in its own layer
    /// when [`Self::set_in_window_popup_menus`] is enabled).
    #[inline(always)]
    pub fn set_on_popup_menu(&mut self, f: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>) { self.hooks.on_popup_menu = f; }

    #[inline(always)]
    pub fn set_system_contrast(&mut self, contrast: Option<crate::SystemContrast>) { self.core_mut().set_system_contrast(contrast); }

    #[inline(always)]
    pub fn set_system_increased_contrast(&mut self, on: bool) { self.core_mut().set_system_increased_contrast(on); }

    #[inline(always)]
    pub fn system_increased_contrast(&self) -> bool { self.core().system_increased_contrast() }

    #[inline(always)]
    pub fn set_system_reduced_transparency(&mut self, reduced: bool) { self.core_mut().set_system_reduced_transparency(reduced); }

    #[inline(always)]
    pub fn system_reduced_transparency(&self) -> bool { self.core().host.system_reduced_transparency() }

    /// Sets the host reduced-motion preference, marking the view dirty when it changes.
    ///
    /// [`Self::system_reduced_motion`] updates immediately; [`Self::reduced_motion`] and the
    /// retained animation scene reflect the new effective value on the next committed
    /// [`Self::frame`] (unless the view overrides it with
    /// [`Cx::reduced_motion`](crate::Cx::reduced_motion)).
    #[inline(always)]
    pub fn set_system_reduced_motion(&mut self, reduced: bool) { self.core_mut().set_system_reduced_motion(reduced); }

    /// The host reduced-motion preference set via [`Self::set_system_reduced_motion`] (`false` by
    /// default). Contrast with [`Self::reduced_motion`], which returns the effective committed
    /// value after any per-commit [`Cx::reduced_motion`](crate::Cx::reduced_motion) override.
    #[inline(always)]
    pub fn system_reduced_motion(&self) -> bool { self.core().host.system_reduced_motion() }

    /// Effective reduced-motion flag from the last commit (`false` by default).
    ///
    /// Each commit seeds this from [`Self::system_reduced_motion`], applies any
    /// [`Cx::reduced_motion`](crate::Cx::reduced_motion) override, and synchronizes the retained
    /// animation scene. Copy this `bool` out before borrowing `&mut self.state` when both are
    /// needed in the same scope.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (100.0, 100.0), Env::default());
    /// rt.set_system_reduced_motion(true);
    /// rt.frame(0.0);
    /// assert!(rt.reduced_motion());
    /// ```
    #[inline(always)]
    pub fn reduced_motion(&self) -> bool { self.core().reduced_motion() }

    /// Effective animation clock scale from the last commit (`1.0` by default; `0.0` pauses
    /// window-clock motion).
    ///
    /// Configured from the view via [`Cx::time_scale`](crate::Cx::time_scale), which clamps to
    /// `0.0..=8.0` and normalizes `NaN` to `1.0`.
    ///
    /// ```
    /// use rune::{Cx, El, Env, Runtime, el};
    ///
    /// fn view(_: &(), cx: &mut Cx<()>) -> El { cx.time_scale(0.5); el() }
    /// let mut rt = Runtime::new((), view, (100.0, 100.0), Env::default());
    /// assert_eq!(rt.time_scale(), 1.0);
    /// rt.frame(0.0);
    /// assert_eq!(rt.time_scale(), 0.5);
    /// ```
    #[inline(always)]
    pub fn time_scale(&self) -> f32 { self.core().time_scale() }

    /// Sets the host caret blink `(on, off)` durations in seconds, or `None` when the OS
    /// disables caret blinking (steady caret). Non-positive or non-finite values disable blinking.
    #[inline(always)]
    pub fn set_system_caret_blink(&mut self, period: Option<(f64, f64)>) {
        let timing = period.and_then(|(on, off)| crate::platform::caret_blink::CaretBlinkTiming::from_secs(on, off));
        self.core_mut().set_system_caret_blink(timing);
    }

    /// Host caret blink `(on, off)` durations in seconds, or `None` when OS blinking is disabled.
    #[inline(always)]
    pub fn system_caret_blink(&self) -> Option<(f64, f64)> {
        self.core().host.system_caret_blink().map(crate::platform::caret_blink::CaretBlinkTiming::as_secs_pair)
    }

    #[inline(always)]
    pub fn set_system_text_scale(&mut self, scale: f32) { self.core_mut().set_system_text_scale(scale); }

    #[inline(always)]
    pub fn system_text_scale(&self) -> f32 { self.core().system_text_scale() }

    /// Sets the preferred language list reported by [`Cx::system_languages`] and [`Cx::locale`]
    /// as BCP 47 tags in preference order, overriding the lazily queried platform languages.
    /// Empty and duplicate tags are dropped; a change re-runs the view and its memos.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new(
    ///     (),
    ///     |_: &(), cx| { let _ = cx.locale(); el() },
    ///     (200.0, 120.0),
    ///     Env::default(),
    /// );
    /// rt.set_languages(["ar-EG", "en-US"]);
    /// rt.frame(0.0);
    /// ```
    #[inline(always)]
    pub fn set_languages(&mut self, languages: impl IntoIterator<Item = impl AsRef<str>>) {
        self.core_mut().set_languages(languages.into_iter().map(|s| s.as_ref().to_owned()).collect());
    }

    #[inline(always)]
    pub(crate) fn system_scroll_bars_state(&self) -> crate::platform::scroll_bars::SystemScrollBars { self.core().system_scroll_bars_state() }

    #[inline(always)]
    pub(crate) fn set_system_scroll_bars_state(&mut self, next: crate::platform::scroll_bars::SystemScrollBars) { self.core_mut().set_system_scroll_bars_state(next); }

    #[inline(always)]
    pub fn set_system_scroll_bars(&mut self, bars: crate::ScrollBars) { self.core_mut().set_system_scroll_bars(bars); }

    #[inline(always)]
    pub fn system_scroll_bars(&self) -> crate::ScrollBars { self.core().host.system_scroll_bars() }

    #[inline(always)]
    pub fn set_system_scroller_overlay(&mut self, overlay: bool) { self.core_mut().set_system_scroller_overlay(overlay); }

    #[inline(always)]
    pub fn system_scroller_overlay(&self) -> bool { self.core().host.system_scroller_overlay() }

    #[inline(always)]
    pub fn set_system_scroller_jumps(&mut self, jumps: bool) { self.core_mut().set_system_scroller_jumps(jumps); }

    #[inline(always)]
    pub fn system_scroller_jumps(&self) -> bool { self.core().host.system_scroller_jumps() }

    #[inline(always)]
    pub fn overlay_scroll_bars(&self) -> bool { self.core().host.overlay_scroll_bars() }

    /// Whether [`Cx::touch_controls`] currently reports native coarse touch controls.
    #[inline(always)]
    pub fn touch_controls(&self) -> bool { self.core().touch_controls() }

    /// Sets whether [`Cx::touch_controls`] (and [`Cx::hover_none`]) report coarse touch controls
    /// natively. A change re-runs the view and its memos.
    #[inline(always)]
    pub fn set_touch_controls(&mut self, touch: bool) { self.core_mut().set_touch_controls(touch); }

    /// Registers font bytes (TTF, OTF, TTC, or variable font) into the process-wide font
    /// collection at runtime, returning the registered family names in registration order.
    ///
    /// Pass bytes loaded off the UI thread (or embedded bytes); never read font files on the UI
    /// thread. Invalidates this runtime's shaped layouts, memoized subtrees, and layout
    /// measurements immediately when new faces are added; every other window, overlay, and
    /// [`rune::text::measure`](crate::text::measure) picks them up too.
    ///
    /// ```no_run
    /// # let mut rt: rune::Runtime<()> = unimplemented!();
    /// # let bytes: Vec<u8> = Vec::new();
    /// let families = rt.add_font(bytes);
    /// if let Some(family) = families.first() {
    ///     rt.set_font_families(family, "ui-monospace");
    /// }
    /// ```
    #[inline(always)]
    pub fn add_font(&mut self, bytes: impl Into<std::sync::Arc<[u8]>>) -> Vec<String> { self.core_mut().add_font(bytes) }

    #[inline(always)]
    pub fn set_font_families(&mut self, sans: &str, mono: &str) { self.core_mut().set_font_families(sans, mono); }

    #[inline(always)]
    pub fn font_families(&self) -> (&str, &str) { self.core().font_families() }

    /// Sets or clears the opt-in preferred emoji font family across every runtime on this thread
    /// (and windows opened later), as [`Tx::set_emoji_family`](crate::Tx::set_emoji_family) does
    /// from a handler.
    ///
    /// Precedence for emoji graphemes is: this explicit `emoji_family` first, then any colour
    /// emoji font explicitly named in the active family stack, then the lazily loaded system emoji
    /// font, then the active text stack. Pass `None` or an empty string to restore default emoji
    /// fallback.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
    /// rt.set_emoji_family(Some("Twemoji"));
    /// assert_eq!(rt.emoji_family(), Some("Twemoji"));
    /// rt.set_emoji_family(None);
    /// assert_eq!(rt.emoji_family(), None);
    /// ```
    #[inline(always)]
    pub fn set_emoji_family(&mut self, family: Option<&str>) { self.core_mut().set_emoji_family(family); }

    /// The opt-in preferred emoji font family, or `None` when using default emoji fallback.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
    /// assert_eq!(rt.emoji_family(), None);
    /// ```
    #[inline(always)]
    pub fn emoji_family(&self) -> Option<&str> { self.core().emoji_family() }

    /// Sets or clears a per-script fallback font family across every runtime on this thread
    /// (matching [`Tx::set_script_fallback`](crate::Tx::set_script_fallback)).
    #[inline(always)]
    pub fn set_script_fallback(&mut self, script: impl Into<crate::ScriptTag>, family: Option<&str>) {
        self.core_mut().set_script_fallback(script, family);
    }

    /// Replaces the entire per-script fallback font map across every runtime on this thread
    /// (matching [`Tx::set_script_fallbacks`](crate::Tx::set_script_fallbacks)).
    #[inline(always)]
    pub fn set_script_fallbacks<T, F>(&mut self, entries: impl IntoIterator<Item = (T, F)>)
    where
        T: Into<crate::ScriptTag>,
        F: AsRef<str>,
    {
        self.core_mut().set_script_fallback_map(crate::text::build_script_map(entries));
    }

    /// Registered fallback family names for ISO 15924 `script` on this runtime (empty when none).
    #[inline(always)]
    pub fn script_fallback(&self, script: impl Into<crate::ScriptTag>) -> &[String] {
        self.core().script_fallback(script)
    }

    /// Invalidates cached text layouts, memos, and leaf measurements when an external
    /// [`TextMeasurer`](crate::text::TextMeasurer) changes its metrics (for example cell size or
    /// zoom), triggering a full rebuild and relayout on the next frame.
    #[inline(always)]
    pub fn invalidate_text_measurements(&mut self) { self.core_mut().invalidate_text_measurements(); }

    #[inline(always)]
    pub(crate) fn follow_font_families(&mut self) -> bool { self.core_mut().follow_font_families() }

    /// Enables or disables sRGB-encoded blending for translucent fills, shadows, blurs, images
    /// and video, matching [`App::srgb_blend`](crate::App::srgb_blend).
    ///
    /// On by default (`true`), matching `App` windows and [`crate::render::OFFSCREEN_FORMAT`].
    /// Pass `false` to blend in linear light (paired with [`crate::render::OFFSCREEN_FORMAT_LINEAR`]
    /// and [`Renderer::set_srgb_blend`](crate::render::Renderer::set_srgb_blend) set to `false`).
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// assert!(rt.srgb_blend());
    /// rt.set_srgb_blend(false);
    /// assert!(!rt.srgb_blend());
    /// ```
    #[inline(always)]
    pub fn set_srgb_blend(&mut self, enabled: bool) { self.core_mut().set_srgb_blend(enabled); }

    /// Whether this runtime blends colours in sRGB-encoded space (`true` by default).
    #[inline(always)]
    pub fn srgb_blend(&self) -> bool { self.core().srgb_blend() }

    /// Pauses (`true`) or resumes (`false`) every animated raster image (`GIF`, `WebP`, `APNG`)
    /// drawn in this runtime without rebuilding the view, matching
    /// [`Tx::set_animated_images_paused`](crate::Tx::set_animated_images_paused) (`false` by
    /// default).
    ///
    /// While paused, visible animated images hold their currently displayed frame with zero
    /// frame-advance timer wakes or background stream prefetches, and newly inserted animated
    /// images hold their initial frame. Resuming continues smoothly from each held frame without
    /// fast-forwarding across the paused interval. Per-view
    /// [`AnimationControl`](crate::AnimationControl) pause flags remain independent.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// assert!(!rt.animated_images_paused());
    /// rt.set_animated_images_paused(true);
    /// assert!(rt.animated_images_paused());
    /// rt.set_animated_images_paused(false);
    /// assert!(!rt.animated_images_paused());
    /// ```
    #[inline(always)]
    pub fn set_animated_images_paused(&mut self, paused: bool) {
        self.core_mut().set_animated_images_paused(paused);
    }

    /// Whether animated raster images drawn in this runtime are currently paused (`false` by
    /// default).
    #[inline(always)]
    pub fn animated_images_paused(&self) -> bool {
        self.core().animated_images_paused()
    }

    /// Enables or disables a transparent alpha background for this runtime, matching
    /// [`WindowOptions::transparent`](crate::WindowOptions::transparent) (`false` by default).
    ///
    /// When enabled (and no opaque backdrop fallback is active), [`Self::clear_color`] returns
    /// `[0.0, 0.0, 0.0, 0.0]` instead of the root element's opaque fill, allowing headless and
    /// offscreen renders to exercise transparent compositing.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    /// assert!(!rt.transparent());
    /// rt.set_transparent(true);
    /// assert!(rt.transparent());
    /// assert_eq!(rt.clear_color(), [0.0, 0.0, 0.0, 0.0]);
    /// ```
    #[inline(always)]
    pub fn set_transparent(&mut self, transparent: bool) { self.core_mut().set_transparent(transparent); }

    /// Whether this runtime uses a transparent alpha background (`false` by default).
    ///
    /// In compositors that also hold `&mut rt.state`, copy `let transparent = rt.transparent();`
    /// before taking the mutable borrow on `rt.state` so the borrow checker sees disjoint usage.
    #[inline(always)]
    pub fn transparent(&self) -> bool { self.core().transparent() }

    /// Set the maximum number of native `El::system_material` views this runtime admits per frame
    /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64), as
    /// [`App::max_native_materials`](crate::App::max_native_materials) does for a window.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
    /// rt.set_max_native_materials(8);
    /// assert_eq!(rt.max_native_materials(), 8);
    /// ```
    #[inline(always)]
    pub fn set_max_native_materials(&mut self, max: usize) { self.core_mut().set_max_native_materials(max); }

    /// Maximum number of native `El::system_material` views this runtime admits per frame.
    #[inline(always)]
    pub fn max_native_materials(&self) -> usize { self.core().max_native_materials() }

    /// Cap the wake rate (Hz) used when `El::reveal` word fades are the only active animation
    /// (`0.0`, default = full display rate; positive finite values clamp to at least `1.0` Hz,
    /// non-positive or non-finite values normalize to `0.0`).
    ///
    /// `30.0` Hz is recommended because it divides both 60 Hz and 120 Hz displays cleanly without
    /// beat judder (Apple WWDC21 Session 10147), though any positive rate (such as `40.0`) is
    /// accepted. When any other animation is active alongside a word fade, the fade rides along at
    /// that animation's full rate.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
    /// assert_eq!(rt.reveal_fps(), 0.0);
    /// rt.set_reveal_fps(30.0);
    /// assert_eq!(rt.reveal_fps(), 30.0);
    /// rt.set_reveal_fps(0.0);
    /// assert_eq!(rt.reveal_fps(), 0.0);
    /// ```
    #[inline(always)]
    pub fn set_reveal_fps(&mut self, fps: f32) { self.core_mut().set_reveal_fps(fps); }

    /// Wake-rate cap (Hz) used when `El::reveal` word fades are the only active animation, or
    /// `0.0` when fades run at full display rate.
    ///
    /// ```
    /// use rune::{Env, Runtime, el};
    ///
    /// let rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
    /// assert_eq!(rt.reveal_fps(), 0.0);
    /// ```
    #[inline(always)]
    pub fn reveal_fps(&self) -> f32 { self.core().reveal_fps() }

    #[inline(always)]
    pub fn fade_stops(&self) -> [f32; 2] { self.core().fade_stops() }

    #[inline(always)]
    pub fn set_font_smoothing(&mut self, mode: crate::FontSmoothing) { self.core_mut().set_font_smoothing(mode); }

    #[inline(always)]
    pub fn font_smoothing(&self) -> crate::FontSmoothing { self.core().font_smoothing() }

    #[inline(always)]
    pub fn set_subpixel_order(&mut self, order: crate::SubpixelOrder) { self.core_mut().set_subpixel_order(order); }

    #[inline(always)]
    pub fn subpixel_order(&self) -> crate::SubpixelOrder { self.core().subpixel_order() }

    #[inline(always)]
    pub fn clear_color(&self) -> [f32; 4] { self.core().clear_color() }

    /// Overrides the visible unoccluded viewport rectangle `[x, y, width, height]` in logical
    /// window points reported by [`Cx::visible_viewport`](crate::Cx::visible_viewport) (divided
    /// by [`Cx::zoom`](crate::Cx::zoom) and clamped to [`Cx::window_size`](crate::Cx::window_size)).
    /// Negative and non-finite components clamp to `0.0`. Pass `None` to restore automatic
    /// derivation from the host visual viewport / [`Cx::keyboard_inset`](crate::Cx::keyboard_inset).
    /// Marks the view dirty only when the value changes and the last commit read a viewport metric.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let [_, y, _, h] = cx.visible_viewport();
    ///     col().child(el().key(if y == 24.0 && h == 362.0 { "ok" } else { "bad" }).size(10.0, 10.0))
    /// }
    /// let mut rt = Runtime::new((), view, (390.0, 699.0), Env::default());
    /// rt.set_visible_viewport(Some([0.0, 24.0, 390.0, 362.0]));
    /// rt.frame(0.0);
    /// assert!(rt.find("ok").is_some());
    /// ```
    #[inline(always)]
    pub fn set_visible_viewport(&mut self, rect: Option<[f32; 4]>) {
        self.core_mut().set_visible_viewport(rect);
    }

    /// Overrides the stable pre-keyboard layout viewport size `(width, height)` in logical window
    /// points reported by [`Cx::unoccluded_viewport_size`](crate::Cx::unoccluded_viewport_size)
    /// (divided by [`Cx::zoom`](crate::Cx::zoom)). Negative and non-finite dimensions clamp to
    /// `0.0`. Pass `None` to fall back to [`Cx::window_size`](crate::Cx::window_size). Marks the
    /// view dirty only when the value changes and the last commit read a viewport metric.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, col, el};
    /// fn view(_: &(), cx: &mut Cx<()>) -> El {
    ///     let (_, h) = cx.unoccluded_viewport_size();
    ///     col().child(el().key(if h == 844.0 { "stable" } else { "shrunk" }).size(10.0, 10.0))
    /// }
    /// let mut rt = Runtime::new((), view, (390.0, 460.0), Env::default());
    /// rt.set_unoccluded_viewport_size(Some((390.0, 844.0)));
    /// rt.frame(0.0);
    /// assert!(rt.find("stable").is_some());
    /// ```
    #[inline(always)]
    pub fn set_unoccluded_viewport_size(&mut self, size: Option<(f32, f32)>) {
        self.core_mut().set_unoccluded_viewport_size(size);
    }

    /// Sets whether the host currently shrank the root layout viewport for the software keyboard,
    /// reported by [`Cx::keyboard_resizes_viewport`](crate::Cx::keyboard_resizes_viewport) (for
    /// example, simulating Firefox Android or Chrome Android `resizes-content` in headless
    /// tests). Marks the view dirty only when changed and the last commit read a viewport metric.
    #[inline(always)]
    pub fn set_keyboard_resizes_viewport(&mut self, resizes: bool) {
        self.core_mut().set_keyboard_resizes_viewport(resizes);
    }

    /// Current Extended Dynamic Range (EDR) headroom of the display hosting this window, matching
    /// [`Cx::edr_headroom`](crate::Cx::edr_headroom) and
    /// [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom). Defaults to
    /// [`EdrHeadroom::SDR`](crate::EdrHeadroom::SDR) (`1.0`) on SDR displays, unsupported
    /// platforms, and headless runs until set with [`Self::set_edr_headroom`].
    #[inline(always)]
    pub fn edr_headroom(&self) -> crate::EdrHeadroom {
        self.core().edr_headroom()
    }

    /// Overrides the [`EdrHeadroom`](crate::EdrHeadroom) reported by
    /// [`Cx::edr_headroom`](crate::Cx::edr_headroom),
    /// [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom), and [`Self::edr_headroom`]
    /// (for headless tests or custom embedding hosts). Non-finite and sub-`1.0` values sanitize
    /// to `1.0`, `potential` clamps to at least `current`, and non-positive or non-finite
    /// `reference` normalizes to `None`. Marks the view dirty only when changed and the last
    /// commit read [`Cx::edr_headroom`](crate::Cx::edr_headroom).
    #[inline(always)]
    pub fn set_edr_headroom(&mut self, headroom: crate::EdrHeadroom) {
        self.core_mut().set_edr_headroom(headroom);
    }
}
