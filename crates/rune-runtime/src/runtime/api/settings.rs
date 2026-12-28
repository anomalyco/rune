//! System settings, fonts, blend, materials and appearance forwarders on `Runtime`.

use super::*;

macro_rules! runtime_core_forwarders {
    (@ref $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*) -> $ret:ty; )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&self $(, $a: $ty)*) -> $ret { self.core().$fn($($a),*) }
        )*
    };
    (@host $( $(#[$m:meta])* $vis:vis fn $fn:ident () -> $ret:ty; )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&self) -> $ret { self.core().host.$fn() }
        )*
    };
    (@mut_void $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*); )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&mut self $(, $a: $ty)*) { self.core_mut().$fn($($a),*); }
        )*
    };
    (@mut $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*) -> $ret:ty; )*) => {
        $(
            $(#[$m])*
            #[inline(always)]
            $vis fn $fn(&mut self $(, $a: $ty)*) -> $ret { self.core_mut().$fn($($a),*) }
        )*
    };
}

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    runtime_core_forwarders! { @ref
        /// The key of the window hosting this runtime, matching [`Cx::window_key`] and
        /// [`Tx::window_key`]. Returns `None` for a standalone headless `Runtime` unless set with
        /// [`Self::set_window_key`].
        pub fn window_key() -> Option<&str>;
        /// The browser page's current URL reported by [`Cx::current_url`], seeded on web startup
        /// and kept in sync across `popstate`, `hashchange`, `Tx::push_url`, and `Tx::replace_url`.
        /// Returns `None` on native unless set via [`Self::set_current_url`].
        pub fn current_url() -> Option<&str>;
        /// The opt-in leftmost app-menu title reported by [`Cx::app_menu_title`], or `None` by
        /// default unless set via [`App::app_menu_title`](crate::App::app_menu_title),
        /// [`AppHandle::set_app_menu_title`](crate::AppHandle::set_app_menu_title), or
        /// [`Self::set_app_menu_title`].
        pub fn app_menu_title() -> Option<&str>;
        #[doc(hidden)] pub fn system_accent() -> crate::SystemAccent;
        /// Whether menu access-key underline cues are currently visible on this window.
        pub fn keyboard_cues() -> bool;
        /// The [`KeyPlatform`](crate::KeyPlatform) active for this runtime's chord matching,
        /// keymap resolution, and built-in editing shortcuts (defaults to
        /// [`KeyPlatform::current()`](crate::KeyPlatform::current)).
        pub fn key_platform() -> crate::KeyPlatform;
        /// Whether pop-up and text-field menus route to
        /// [`App::on_popup_menu`](crate::App::on_popup_menu) /
        /// [`App::on_field_menu`](crate::App::on_field_menu) on macOS and Windows too (default `false`).
        pub fn in_window_popup_menus() -> bool;
        pub fn system_increased_contrast() -> bool;
        pub fn system_reduced_transparency() -> bool;
        /// Host Bold Text accessibility preference ([`Cx::bold_text`]; `false` by default).
        pub fn bold_text() -> bool;
        /// Host Button Shapes accessibility preference ([`Cx::button_shapes`]; `false` by default).
        pub fn button_shapes() -> bool;
        /// Host Differentiate Without Color accessibility preference ([`Cx::differentiate_without_color`]; `false` by default).
        pub fn differentiate_without_color() -> bool;
        /// Host Invert Colors / Smart Invert preference ([`Cx::invert_colors`]; `false` by default).
        pub fn invert_colors() -> bool;
        /// The host reduced-motion preference set via [`Self::set_system_reduced_motion`] (`false` by
        /// default). Contrast with [`Self::reduced_motion`], which returns the effective committed
        /// value after any per-commit [`Cx::reduced_motion`](crate::Cx::reduced_motion) override.
        pub fn system_reduced_motion() -> bool;
        /// Host natural scrolling preference ([`Cx::natural_scrolling`]; `None` by default).
        pub fn natural_scrolling() -> Option<bool>;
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
        pub fn reduced_motion() -> bool;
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
        pub fn time_scale() -> f32;
        pub fn system_text_scale() -> f32;
        /// What [`Cx::system_hour_cycle`] currently reports.
        pub fn system_hour_cycle() -> crate::HourCycle;
        /// Whether [`Cx::large_content_viewer_enabled`] currently reports that the iOS Large
        /// Content Viewer (`UILargeContentViewerInteraction.isEnabled`) is active.
        pub fn large_content_viewer_enabled() -> bool;
        #[doc(hidden)] pub fn system_scroll_bars_state() -> rune_core::system_prefs::SystemScrollBars;
        /// Whether [`Cx::touch_controls`] currently reports native coarse touch controls.
        pub fn touch_controls() -> bool;
        pub fn font_families() -> (&str, &str);
        /// The opt-in preferred emoji font family, or `None` when using default emoji fallback.
        ///
        /// ```
        /// use rune::{Env, Runtime, el};
        ///
        /// let rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
        /// assert_eq!(rt.emoji_family(), None);
        /// ```
        pub fn emoji_family() -> Option<&str>;
        /// Registered fallback family names for ISO 15924 `script` on this runtime (empty when none).
        pub fn script_fallback(script: impl Into<crate::ScriptTag>) -> &[String];
        /// Registered default OpenType `(tag, value)` features for `family` on this runtime (empty when none).
        pub fn family_features(family: impl AsRef<str>) -> &[([u8; 4], u16)];
        /// Whether this runtime blends colours in sRGB-encoded space (`true` by default).
        pub fn srgb_blend() -> bool;
        /// Whether element-local TPDF dithering is enabled on 8-bit render targets (`true` by default).
        pub fn dither() -> bool;
        /// Requested wide-color drawable depth ([`crate::WideColorDepth::Float16`] by default).
        pub fn wide_color_depth() -> crate::WideColorDepth;
        /// Whether animated raster images drawn in this runtime are currently paused (`false` by
        /// default).
        pub fn animated_images_paused() -> bool;
        /// Whether this runtime uses a transparent alpha background (`false` by default).
        ///
        /// In compositors that also hold `&mut rt.state`, copy `let transparent = rt.transparent();`
        /// before taking the mutable borrow on `rt.state` so the borrow checker sees disjoint usage.
        pub fn transparent() -> bool;
        /// Maximum number of native `El::system_material` views this runtime admits per frame.
        pub fn max_native_materials() -> usize;
        /// Wake-rate cap (Hz) used when `El::reveal` word fades are the only active animation, or
        /// `0.0` when fades run at full display rate.
        ///
        /// ```
        /// use rune::{Env, Runtime, el};
        ///
        /// let rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::default());
        /// assert_eq!(rt.reveal_fps(), 0.0);
        /// ```
        pub fn reveal_fps() -> f32;
        pub fn fade_stops() -> [f32; 2];
        pub fn font_smoothing() -> crate::FontSmoothing;
        /// Active numeric text raster tuning overrides layered on top of
        /// [`Self::font_smoothing`].
        pub fn text_tuning() -> crate::text::TextTuning;
        /// Whether fixed-scale translation/scroll glides may switch Windfoil text to per-pixel
        /// outlines (`true` by default; `false` on low-fill-rate GPUs).
        pub fn outline_gliding() -> bool;
        pub fn subpixel_order() -> crate::SubpixelOrder;
        pub fn clear_color() -> [f32; 4];
        /// Current Extended Dynamic Range (EDR) headroom of the display hosting this window, matching
        /// [`Cx::edr_headroom`](crate::Cx::edr_headroom) and
        /// [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom). Defaults to
        /// [`EdrHeadroom::SDR`](crate::EdrHeadroom::SDR) (`1.0`) on SDR displays, unsupported
        /// platforms, and headless runs until set with [`Self::set_edr_headroom`].
        pub fn edr_headroom() -> crate::EdrHeadroom;
        /// Current compilation readiness status of custom element shader `spec`, matching
        /// [`Cx::shader_status`](crate::Cx::shader_status). Defaults to
        /// [`ShaderStatus::Pending`](crate::ShaderStatus::Pending) for unseen specs and in
        /// headless runs until updated via [`Self::set_shader_status`].
        pub fn shader_status(spec: &crate::ShaderSpec) -> crate::ShaderStatus;
        /// Shorthand for `self.shader_status(spec).is_ready()`, matching
        /// [`Cx::is_shader_ready`](crate::Cx::is_shader_ready).
        pub fn is_shader_ready(spec: &crate::ShaderSpec) -> bool;
        /// Current host network reachability snapshot, matching
        /// [`Cx::network_status`](crate::Cx::network_status). Defaults to
        /// [`NetworkStatus::UNKNOWN`](crate::NetworkStatus::UNKNOWN) until a platform monitor
        /// reports or headless tests call [`Self::set_network_status`].
        pub fn network_status() -> crate::NetworkStatus;
        /// Window-scoped settled rendering tier backing this runtime, or `None` while probing /
        /// pending CPU-first handover or in an unclassified headless/web runtime, matching
        /// [`Cx::render_tier`](crate::Cx::render_tier).
        pub fn render_tier() -> Option<crate::RenderTier>;
        /// Active per-screen mobile system chrome preferences, matching
        /// [`Cx::system_chrome`](crate::Cx::system_chrome).
        pub fn system_chrome() -> crate::SystemChrome;
        /// Whether this window currently requests system shortcut inhibition (default `false`).
        pub fn inhibits_shortcuts() -> bool;
        /// Live platform status of system shortcut inhibition, matching [`Cx::shortcuts_inhibit_status`](crate::Cx::shortcuts_inhibit_status).
        pub fn shortcuts_inhibit_status() -> crate::ShortcutsInhibitStatus;
    }

    /// Sets what [`Cx::system_chrome`](crate::Cx::system_chrome) reports and queues the update
    /// for mobile hosts, marking the view dirty when the preferences change. Returns `true` when
    /// the stored value changed.
    #[inline(always)]
    pub fn set_system_chrome(&mut self, chrome: crate::SystemChrome) -> bool {
        self.core_mut().set_system_chrome(chrome)
    }
    /// Sets [`Cx::shortcuts_inhibit_status`](crate::Cx::shortcuts_inhibit_status) in headless tests, dirtying views only when read.
    #[inline(always)]
    pub fn set_shortcuts_inhibit_status(&mut self, status: crate::ShortcutsInhibitStatus) -> bool {
        self.core_mut().sync_shortcuts_inhibit_status(status)
    }

    runtime_core_forwarders! { @host
        pub fn system_scroll_bars() -> crate::ScrollBars;
        pub fn system_scroller_overlay() -> bool;
        pub fn system_scroller_jumps() -> bool;
        pub fn overlay_scroll_bars() -> bool;
    }

    runtime_core_forwarders! { @mut_void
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
        pub fn set_window_key(key: Option<&str>);
        /// Sets what [`Cx::current_url`] and [`Self::current_url`] report in headless tests
        /// without invoking [`App::on_url_change`](crate::App::on_url_change), marking the view
        /// and any memos that read it dirty when it changes. Empty strings normalize to `None`.
        pub fn set_current_url(url: Option<&str>);
        /// Sets the host dark-mode preference reflected in [`Self::env`] and
        /// [`Cx::system_dark`](crate::Cx::system_dark), marking the view dirty when it changes.
        pub fn set_system_dark(dark: bool);
        pub fn set_titlebar_inset(points: f32);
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
        pub fn set_window_manager_state(state: crate::WindowManagerState);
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
        pub fn set_maximized(maximized: bool);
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
        pub fn set_full_screen(full_screen: bool);
        /// Sets what [`Cx::has_native_menubar`] reports for headless tests, marking the view and
        /// its memos dirty when it changes.
        ///
        /// Native hosts set this automatically (`true` on macOS desktop windows and standard
        /// OS-decorated Windows windows with an attached Win32 menu bar; `false` on Linux, web,
        /// mobile, overlays, and custom-titlebar or borderless Windows windows). Headless runs
        /// default to `false`.
        ///
        /// ```
        /// # use rune::{Cx, El, Env, Runtime, el};
        /// fn view(_: &(), cx: &mut Cx<()>) -> El {
        ///     el().key(if cx.has_native_menubar() { "native" } else { "fallback" }).size(40.0, 20.0)
        /// }
        /// let mut rt = Runtime::new((), view, (200.0, 100.0), Env::default());
        /// rt.frame(0.0);
        /// assert!(rt.find("fallback").is_some());
        /// rt.set_has_native_menubar(true);
        /// rt.frame(0.0);
        /// assert!(rt.find("native").is_some());
        /// ```
        pub fn set_has_native_menubar(has_native_menubar: bool);
        /// Sets what [`Cx::app_menu_title`] reports for headless tests, marking the view and its
        /// memos dirty when it changes. Empty or whitespace-only strings normalize to `None`.
        pub fn set_app_menu_title(title: Option<&str>);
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
        pub fn set_window_backdrop(backdrop: crate::WindowBackdrop);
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
        pub fn set_window_backdrop_supported(backdrop: crate::WindowBackdrop, supported: bool);
        /// Sets what [`Cx::native_view_under_supported`] reports in headless tests, marking the
        /// view, its memos, and the next paint dirty when it changes. Defaults to `false`.
        pub fn set_native_view_under_supported(supported: bool);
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
        pub fn set_renderer_kind(kind: crate::RendererKind);
        /// Sets the window-scoped settled rendering tier reported by [`Cx::render_tier`] and
        /// [`Self::render_tier`] for headless tests or hosts, marking the view and its memos dirty
        /// once on a real transition. Defaults to `None` (pending / unclassified).
        ///
        /// ```
        /// # use rune::{Cx, El, Env, RenderTier, Runtime, el};
        /// let mut rt = Runtime::new(
        ///     (),
        ///     |_: &(), cx: &mut Cx<()>| {
        ///         if cx.render_tier().is_some_and(RenderTier::is_software) { el() } else { el().blur(8.0) }
        ///     },
        ///     (200.0, 100.0),
        ///     Env::default(),
        /// );
        /// assert_eq!(rt.render_tier(), None);
        /// rt.set_render_tier(Some(RenderTier::SoftwareCpu));
        /// assert_eq!(rt.render_tier(), Some(RenderTier::SoftwareCpu));
        /// rt.frame(0.0);
        /// ```
        pub fn set_render_tier(tier: Option<crate::RenderTier>);
        pub fn set_system_accent(accent: crate::SystemAccent);
        pub fn set_full_keyboard_access(on: bool);
        pub fn set_tab_visits_controls(on: bool);
        /// Overrides the [`KeyPlatform`](crate::KeyPlatform) used by this runtime for
        /// [`Chord::matches_tx`](crate::Chord::matches_tx),
        /// [`Keybind::matches_tx`](crate::Keybind::matches_tx),
        /// [`Keymap`](crate::Keymap) matching via [`StrokeRef::from_tx`](crate::StrokeRef::from_tx),
        /// and built-in text editing, paste, selection, and caret-browsing shortcuts.
        ///
        /// Defaults to [`KeyPlatform::current()`](crate::KeyPlatform::current). Useful for terminal
        /// hosts on macOS that follow Linux/Ctrl conventions, cross-platform previews, and
        /// deterministic tests.
        ///
        /// ```
        /// use rune::{Env, KeyPlatform, Runtime, el};
        ///
        /// let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 100.0), Env::default());
        /// assert_eq!(rt.key_platform(), KeyPlatform::current());
        /// rt.set_key_platform(KeyPlatform::Linux);
        /// assert_eq!(rt.key_platform(), KeyPlatform::Linux);
        /// ```
        pub fn set_key_platform(platform: crate::KeyPlatform);
        /// Overrides whether menu access-key underline cues are always shown (matching Windows'
        /// `SPI_GETKEYBOARDCUES` setting). Headless runtimes default to `false`.
        pub fn set_keyboard_cues(always_show: bool);
        /// Configures [`App::in_window_popup_menus`](crate::App::in_window_popup_menus) on this runtime.
        pub fn set_in_window_popup_menus(enabled: bool);
        pub fn set_system_contrast(contrast: Option<crate::SystemContrast>);
        pub fn set_system_increased_contrast(on: bool);
        pub fn set_system_reduced_transparency(reduced: bool);
        /// Sets what [`Cx::bold_text`] reports, marking the view and its memos dirty when it changes.
        pub fn set_bold_text(enabled: bool);
        /// Sets what [`Cx::button_shapes`] reports, marking the view and its memos dirty when it changes.
        pub fn set_button_shapes(enabled: bool);
        /// Sets what [`Cx::differentiate_without_color`] reports, marking the view and its memos dirty when it changes.
        pub fn set_differentiate_without_color(enabled: bool);
        /// Sets what [`Cx::invert_colors`] reports, marking the view and its memos dirty when it changes.
        pub fn set_invert_colors(enabled: bool);
        /// Sets the host reduced-motion preference, marking the view dirty when it changes.
        ///
        /// [`Self::system_reduced_motion`] updates immediately; [`Self::reduced_motion`] and the
        /// retained animation scene reflect the new effective value on the next committed
        /// [`Self::frame`] (unless the view overrides it with
        /// [`Cx::reduced_motion`](crate::Cx::reduced_motion)).
        pub fn set_system_reduced_motion(reduced: bool);
        /// Sets what [`Cx::natural_scrolling`] reports, marking the view and its memos dirty when it changes.
        pub fn set_natural_scrolling(enabled: Option<bool>);
        pub fn set_system_text_scale(scale: f32);
        /// Overrides the 12/24-hour clock preference reported by [`Cx::system_hour_cycle`] and
        /// [`Cx::uses_24_hour_time`], marking the view and its memos dirty when it changes.
        pub fn set_system_hour_cycle(cycle: crate::HourCycle);
        /// Overrides [`Cx::large_content_viewer_enabled`] for headless tests or native hosts.
        /// A change re-runs the view and its memos.
        pub fn set_large_content_viewer_enabled(enabled: bool);
        #[doc(hidden)] pub fn set_system_scroll_bars_state(next: rune_core::system_prefs::SystemScrollBars);
        pub fn set_system_scroll_bars(bars: crate::ScrollBars);
        pub fn set_system_scroller_overlay(overlay: bool);
        pub fn set_system_scroller_jumps(jumps: bool);
        /// Sets whether [`Cx::touch_controls`] (and [`Cx::hover_none`]) report coarse touch controls
        /// natively. A change re-runs the view and its memos.
        pub fn set_touch_controls(touch: bool);
        pub fn set_font_families(sans: &str, mono: &str);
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
        pub fn set_emoji_family(family: Option<&str>);
        /// Sets or clears a per-script fallback font family across every runtime on this thread
        /// (matching [`Tx::set_script_fallback`](crate::Tx::set_script_fallback)).
        pub fn set_script_fallback(script: impl Into<crate::ScriptTag>, family: Option<&str>);
        /// Sets (or clears when `css` parses to no features) the default OpenType features for
        /// `family` across every runtime on this thread (matching
        /// [`Tx::set_family_features`](crate::Tx::set_family_features)).
        pub fn set_family_features(family: impl AsRef<str>, css: impl AsRef<str>);
        /// Clears any default OpenType features registered for `family` across every runtime on
        /// this thread (matching [`Tx::clear_family_features`](crate::Tx::clear_family_features)).
        pub fn clear_family_features(family: impl AsRef<str>);
        /// Invalidates cached text layouts, memos, and leaf measurements when an external
        /// [`TextMeasurer`](crate::text::TextMeasurer) changes its metrics (for example cell size or
        /// zoom), triggering a full rebuild and relayout on the next frame.
        pub fn invalidate_text_measurements();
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
        pub fn set_srgb_blend(enabled: bool);
        /// Enables or disables element-local TPDF dithering on 8-bit render targets (`true` by default).
        pub fn set_dither(enabled: bool);
        /// Switches the requested wide-color drawable depth, matching
        /// [`Tx::set_wide_color_depth`](crate::Tx::set_wide_color_depth).
        pub fn set_wide_color_depth(depth: crate::WideColorDepth);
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
        pub fn set_animated_images_paused(paused: bool);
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
        pub fn set_transparent(transparent: bool);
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
        pub fn set_max_native_materials(max: usize);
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
        pub fn set_reveal_fps(fps: f32);
        pub fn set_font_smoothing(mode: crate::FontSmoothing);
        /// Overrides numeric text raster tuning (dilation weight, coverage gamma, and DirectWrite
        /// contrast) layered on top of [`Self::font_smoothing`] from the next frame.
        pub fn set_text_tuning(tuning: crate::text::TextTuning);
        /// Controls whether fixed-scale translation/scroll glides may switch Windfoil text to
        /// per-pixel outlines (`true` by default). Setting this to `false` keeps fixed-scale glides
        /// on cached atlas quads while actual scale animations still emit per-pixel outlines.
        pub fn set_outline_gliding(enabled: bool);
        pub fn set_subpixel_order(order: crate::SubpixelOrder);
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
        pub fn set_visible_viewport(rect: Option<[f32; 4]>);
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
        pub fn set_unoccluded_viewport_size(size: Option<(f32, f32)>);
        /// Sets whether the host currently shrank the root layout viewport for the software keyboard,
        /// reported by [`Cx::keyboard_resizes_viewport`](crate::Cx::keyboard_resizes_viewport) (for
        /// example, simulating Firefox Android or Chrome Android `resizes-content` in headless
        /// tests). Marks the view dirty only when changed and the last commit read a viewport metric.
        pub fn set_keyboard_resizes_viewport(resizes: bool);
        /// Overrides the [`EdrHeadroom`](crate::EdrHeadroom) reported by
        /// [`Cx::edr_headroom`](crate::Cx::edr_headroom),
        /// [`Frame::edr_headroom`](crate::compose::Frame::edr_headroom), and [`Self::edr_headroom`]
        /// (for headless tests or custom embedding hosts). Non-finite and sub-`1.0` values sanitize
        /// to `1.0`, `potential` clamps to at least `current`, and non-positive or non-finite
        /// `reference` normalizes to `None`. Marks the view dirty only when changed and the last
        /// commit read [`Cx::edr_headroom`](crate::Cx::edr_headroom).
        pub fn set_edr_headroom(headroom: crate::EdrHeadroom);
        /// Overrides the [`ShaderStatus`](crate::ShaderStatus) reported for `spec` by
        /// [`Cx::shader_status`](crate::Cx::shader_status),
        /// [`Cx::is_shader_ready`](crate::Cx::is_shader_ready), [`Self::shader_status`], and
        /// [`Self::is_shader_ready`] (for headless tests or custom embedding hosts). Marks the
        /// view dirty and notifies the live waker when the status changed for a spec queried by
        /// the last committed view or a reused `memo` / `region`.
        pub fn set_shader_status(spec: &crate::ShaderSpec, status: crate::ShaderStatus);
    }

    runtime_core_forwarders! { @mut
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
        pub fn add_font(bytes: impl Into<std::sync::Arc<[u8]>>) -> Vec<String>;
        /// Registers static embedded font bytes (`&'static [u8]`) into the process-wide font
        /// collection at runtime with zero heap copy for raw SFNT (TTF, OTF, TTC, or variable
        /// font) slices, returning the registered family names in registration order.
        pub fn add_static_font(bytes: &'static [u8]) -> Vec<String>;
        #[doc(hidden)] pub fn follow_font_families() -> bool;
    }

    /// Sets the host [`NetworkStatus`](crate::NetworkStatus) for
    /// [`Cx::network_status`](crate::Cx::network_status) and [`Self::network_status`], marking
    /// views/memos dirty when read and firing
    /// [`App::on_network_change`](crate::App::on_network_change) strictly on real sanitized
    /// transitions. Returns whether the stored status changed.
    #[inline(always)]
    pub fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        self.set_network_status_all(status)
    }

    /// Monotonic counter incremented on every [`NetworkStatus`](crate::NetworkStatus) transition
    /// and every same-kind network path change reported by the host (such as a VPN toggle or DHCP
    /// IP/gateway switch). Note that desktop fingerprints (Linux and Windows) cannot detect Wi-Fi
    /// AP roaming when interface, gateway, and IP remain unchanged, and WebAssembly remains
    /// status-only.
    #[inline(always)]
    pub fn network_path_generation(&self) -> u64 {
        self.core().network_path_generation()
    }

    /// Emits a same-kind network path change transition for headless tests: increments
    /// [`Self::network_path_generation`] and invokes
    /// [`App::on_network_change`](crate::App::on_network_change) with the current
    /// [`NetworkStatus`](crate::NetworkStatus) without dirtying views or memos that only read
    /// [`Cx::network_status`](crate::Cx::network_status).
    #[inline(always)]
    pub fn notify_network_path_change(&mut self) {
        self.notify_network_path_change_all();
    }

    /// Sets [`App::on_popup_menu`](crate::App::on_popup_menu) on this runtime, for hosts that build
    /// it without an `App` (such as an embedded `LayerHost` drawing pop-up menus in its own layer
    /// when [`Self::set_in_window_popup_menus`] is enabled).
    #[inline(always)]
    pub fn set_on_popup_menu(&mut self, f: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>) { self.hooks.on_popup_menu = f; }

    /// Installs or clears [`App::on_clock_change`](crate::App::on_clock_change) directly on this
    /// runtime (useful in headless tests or embedded hosts).
    #[inline(always)]
    pub fn set_on_clock_change(&mut self, f: Option<fn(&mut S, crate::ClockChangeKind, &mut Tx)>) {
        self.hooks.on_clock_change = f;
        self.core_mut().host.has_on_clock_change = f.is_some();
    }

    /// Builder-style helper installing [`App::on_clock_change`](crate::App::on_clock_change) on
    /// this runtime.
    #[inline(always)]
    pub fn on_clock_change(&mut self, f: fn(&mut S, crate::ClockChangeKind, &mut Tx)) {
        self.hooks.on_clock_change = Some(f);
        self.core_mut().host.has_on_clock_change = true;
    }

    /// Current reactive clock/time-zone generation reported by
    /// [`Cx::clock_generation`](crate::Cx::clock_generation).
    #[inline(always)]
    pub fn clock_generation(&self) -> u64 {
        self.core().host.clock_generation.get()
    }

    /// Delivers a system wall-clock, time-zone, or sleep/wake notification to this runtime:
    /// increments [`Cx::clock_generation`](crate::Cx::clock_generation), invalidates views and
    /// memos, invokes `on_clock_change` if registered, and immediately re-evaluates all armed
    /// wall-clock deadlines.
    pub fn notify_clock_change(&mut self, kind: crate::ClockChangeKind) {
        self.notify_clock_change_all(kind);
    }

    /// Pins this runtime's virtual wall clock to `at` at its current logical clock, advancing
    /// lock-step with future [`Self::frame`] steps, for deterministic headless testing of
    /// wall-clock deadlines and clock jumps.
    #[inline(always)]
    pub fn set_wall_time(&mut self, at: crate::time::SystemTime) {
        self.set_wall_time_all(at);
    }

    /// Advances this runtime's virtual wall clock by `by` without advancing the logical clock
    /// (simulating sleep/wake or a forward NTP step).
    #[inline(always)]
    pub fn advance_wall_time(&mut self, by: std::time::Duration) {
        self.advance_wall_time_all(by);
    }

    /// Returns the runtime's current wall-clock time (virtual when set via
    /// [`Self::set_wall_time`] / [`Self::advance_wall_time`], or
    /// [`rune::time::system_now`](crate::time::system_now) live).
    #[inline(always)]
    pub fn wall_time(&self) -> crate::time::SystemTime {
        self.core().wall_time_core()
    }

    /// Sets the host caret blink `(on, off)` durations in seconds, or `None` when the OS
    /// disables caret blinking (steady caret). Non-positive or non-finite values disable blinking.
    #[inline(always)]
    pub fn set_system_caret_blink(&mut self, period: Option<(f64, f64)>) {
        self.core_mut().set_system_caret_blink_secs(period);
    }

    /// Host caret blink `(on, off)` durations in seconds, or `None` when OS blinking is disabled.
    #[inline(always)]
    pub fn system_caret_blink(&self) -> Option<(f64, f64)> {
        self.core().system_caret_blink_secs()
    }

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

    /// Delivers a browser-like history navigation (`popstate` / `hashchange`) to this runtime in
    /// headless tests: updates [`Cx::current_url`] / [`Self::current_url`] and invokes
    /// [`App::on_url_change`](crate::App::on_url_change) when `url` is non-empty and differs
    /// from the current URL.
    /// Consecutive identical URLs are deduplicated and return `false`.
    pub fn notify_url_change(&mut self, url: &str) -> bool {
        self.with_scoped_driver(|core, app| core.notify_url_change(app, url))
    }

    /// Delivers a browser-like `popstate` in headless tests, invoking [`App::on_url_change`](crate::App::on_url_change) even when `url` is unchanged.
    pub fn notify_popstate(&mut self, url: &str) -> bool { self.with_scoped_driver(|core, app| core.notify_popstate(app, url)) }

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

    /// Sets (or clears when `features` is empty) the default OpenType `(tag, value)` features for
    /// `family` across every runtime on this thread (matching
    /// [`Tx::set_family_feature_list`](crate::Tx::set_family_feature_list)).
    #[inline(always)]
    pub fn set_family_feature_list(
        &mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) {
        self.core_mut().set_family_feature_list(family, features);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn clear_color_for(&self, target: [f32; 2]) -> [f32; 4] {
        self.core().clear_color_for(target)
    }
}
