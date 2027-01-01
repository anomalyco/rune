//! The host's system settings: appearance, accent, scroll bars, titlebar inset, keyboard access
//! and reduced motion.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

#[doc(hidden)] pub struct ScrollBarHost {
    #[doc(hidden)] pub state: rune_core::system_prefs::SystemScrollBars,
    #[doc(hidden)] pub runtime_id: u64,
}

impl Default for ScrollBarHost {
    fn default() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self { state: Default::default(), runtime_id: NEXT_ID.fetch_add(1, Ordering::Relaxed) }
    }
}

macro_rules! host_settings {
    (@set $( $(#[$m:meta])* $fn:ident ($ty:ty) => $($field:ident).+; )*) => {
        $(
            $(#[$m])*
            #[inline]
            #[doc(hidden)] pub fn $fn(&mut self, value: $ty) -> bool {
                if self.$($field).+ == value { return false; }
                self.$($field).+ = value;
                true
            }
        )*
    };
    (@set_gen $( $(#[$m:meta])* $fn:ident ($ty:ty) => $field:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            #[doc(hidden)] pub fn $fn(&mut self, value: $ty) -> bool {
                if self.$field == value { return false; }
                self.$field = value;
                self.languages_gen = self.languages_gen.wrapping_add(1);
                true
            }
        )*
    };
    (@set_scroll $( $(#[$m:meta])* $fn:ident ($ty:ty) => $field:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            #[doc(hidden)] pub fn $fn(&mut self, value: $ty) -> bool {
                let mut next = self.scroll_bars.state;
                next.$field = value;
                self.set_system_scroll_bars_state(next)
            }
        )*
    };
    (@get $( $(#[$m:meta])* $fn:ident -> $ty:ty => $($field:ident).+; )*) => {
        $(
            $(#[$m])*
            #[inline]
            #[doc(hidden)] pub fn $fn(&self) -> $ty { self.$($field).+ }
        )*
    };
}

macro_rules! core_host_settings {
    (@dirty_void $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*); )*) => {
        $(
            $(#[$m])*
            #[inline]
            $vis fn $fn(&mut self $(, $a: $ty)*) {
                if self.host.$fn($($a),*) { self.commit.dirty = true; }
            }
        )*
    };
    (@dirty_bool $( $(#[$m:meta])* $vis:vis fn $fn:ident ($($a:ident : $ty:ty),*); )*) => {
        $(
            $(#[$m])*
            #[inline]
            $vis fn $fn(&mut self $(, $a: $ty)*) -> bool {
                let changed = self.host.$fn($($a),*);
                if changed { self.commit.dirty = true; }
                changed
            }
        )*
    };
    (@field $( $(#[$m:meta])* $vis:vis fn $fn:ident -> $ret:ty => $field:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            $vis fn $fn(&self) -> $ret { self.host.$field }
        )*
    };
    (@call $( $(#[$m:meta])* $vis:vis fn $fn:ident -> $ret:ty; )*) => {
        $(
            $(#[$m])*
            #[inline]
            $vis fn $fn(&self) -> $ret { self.host.$fn() }
        )*
    };
}

impl window_requests::HostState {
    host_settings! { @set
        set_titlebar_inset(f32) => titlebar_inset;
        set_maximized(bool) => maximized;
        set_full_screen(bool) => full_screen;
        set_has_native_menubar(bool) => has_native_menubar;
        set_window_backdrop(crate::WindowBackdrop) => window_backdrop;
        set_window_backdrop_supported_mask(u8) => window_backdrop_supported;
        set_native_view_under_supported(bool) => native_view_under_supported;
        set_backdrop_opaque_fallback(bool) => backdrop_opaque_fallback;
        set_system_accent(crate::SystemAccent) => system_accent;
        set_system_contrast(Option<crate::SystemContrast>) => system_contrast;
        set_system_increased_contrast(bool) => system_increased_contrast;
        set_system_reduced_motion(bool) => system_reduced_motion;
        set_system_caret_blink(Option<crate::platform::caret_blink::CaretBlinkTiming>) => system_caret_blink;
        set_system_scroll_bars_state(rune_core::system_prefs::SystemScrollBars) => scroll_bars.state;
        set_window_manager_state(crate::WindowManagerState) => wm_state;
    }

    host_settings! { @set_gen
        set_primary_pointer(cx::PrimaryPointer) => primary_pointer;
        set_bold_text(bool) => system_bold_text;
        set_button_shapes(bool) => system_button_shapes;
        set_differentiate_without_color(bool) => system_differentiate_without_color;
        set_invert_colors(bool) => system_invert_colors;
        set_large_content_viewer_enabled(bool) => large_content_viewer_enabled;
        set_natural_scrolling(Option<bool>) => natural_scrolling;
    }

    host_settings! { @set_scroll
        set_system_scroll_bars(crate::ScrollBars) => bars;
        set_system_scroller_overlay(bool) => scroller_overlay;
        set_system_scroller_jumps(bool) => jump_to_click;
    }

    host_settings! { @get
        /// What [`Cx::accent`] and [`Cx::focus_color`] report, and the colour of default focus
        /// rings. Native windows set it from [`system_accent`](crate::system_accent) and again when
        /// the user picks another accent; a change re-runs the view. Headless runs keep
        /// [`SystemAccent::DEFAULT`](crate::SystemAccent::DEFAULT) unless a test sets one.
        system_accent -> crate::SystemAccent => system_accent;
        /// Host Reduce Transparency preference; false by default in a headless runtime.
        system_reduced_transparency -> bool => system_reduced_transparency;
        /// Host accessibility preference; false by default in a headless runtime.
        system_reduced_motion -> bool => system_reduced_motion;
        system_caret_blink -> Option<crate::platform::caret_blink::CaretBlinkTiming> => system_caret_blink;
        /// Host system text-size scale factor; `1.0` by default in a headless runtime.
        system_text_scale -> f32 => system_text_scale;
        /// Whether iOS Large Content Viewer is active (`false` off iOS and in headless runs).
        large_content_viewer_enabled -> bool => large_content_viewer_enabled;
        system_scroll_bars_state -> rune_core::system_prefs::SystemScrollBars => scroll_bars.state;
        system_scroll_bars -> crate::ScrollBars => scroll_bars.state.bars;
        system_scroller_overlay -> bool => scroll_bars.state.scroller_overlay;
        system_scroller_jumps -> bool => scroll_bars.state.jump_to_click;
    }

    #[inline]
    #[doc(hidden)] pub fn set_window_backdrop_supported(&mut self, backdrop: crate::WindowBackdrop, supported: bool) -> bool {
        let bit = backdrop.support_bit();
        if bit == 0 { return false; }
        let next = if supported { self.window_backdrop_supported | bit } else { self.window_backdrop_supported & !bit };
        if next == self.window_backdrop_supported { return false; }
        self.window_backdrop_supported = next;
        true
    }

    #[inline]
    #[doc(hidden)] pub fn set_system_text_scale(&mut self, scale: f32) -> bool {
        let clean = crate::runtime::host_hooks::sanitize_text_scale(scale);
        if clean.to_bits() == self.system_text_scale.to_bits() { return false; }
        self.system_text_scale = clean;
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[doc(hidden)] pub fn set_languages(&mut self, languages: Vec<String>) -> bool {
        self.system_languages_override = true;
        let normalized = crate::platform::languages::normalize(languages);
        if self.system_languages.as_deref() == Some(normalized.as_slice()) { return false; }
        self.system_languages = Some(Rc::from(normalized));
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    /// Updates OS-derived languages without marking an explicit override, comparing against the
    /// effective list (including the lazy platform cache) so unchanged lists keep the runtime idle.
    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", target_os = "android"))]
    #[doc(hidden)] pub fn set_os_languages(&mut self, languages: Vec<String>) -> bool {
        if self.system_languages_override { return false; }
        let normalized = crate::platform::languages::normalize(languages);
        let same = match &self.system_languages {
            Some(prev) => prev.as_ref() == normalized.as_slice(),
            None => crate::runtime::host_hooks::cached_languages() == normalized.as_slice(),
        };
        if same { return false; }
        self.system_languages = Some(Rc::from(normalized));
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[inline]
    #[doc(hidden)] pub fn system_hour_cycle(&self) -> crate::HourCycle {
        self.system_hour_cycle.unwrap_or_else(crate::runtime::host_hooks::cached_hour_cycle)
    }

    #[doc(hidden)] pub fn set_system_hour_cycle(&mut self, cycle: crate::HourCycle) -> bool {
        self.system_hour_cycle_override = true;
        if self.system_hour_cycle == Some(cycle) { return false; }
        self.system_hour_cycle = Some(cycle);
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    /// Updates the OS-derived 12/24-hour preference without marking an explicit override,
    /// comparing against the effective value so unchanged preferences keep the runtime idle.
    #[doc(hidden)] pub fn set_os_hour_cycle(&mut self, cycle: crate::HourCycle) -> bool {
        if self.system_hour_cycle_override { return false; }
        let same = match self.system_hour_cycle {
            Some(prev) => prev == cycle,
            None => crate::runtime::host_hooks::hour_cycle_is_cached()
                && crate::runtime::host_hooks::cached_hour_cycle() == cycle,
        };
        self.system_hour_cycle = Some(cycle);
        if same { return false; }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    /// Applies a live OS hour-cycle change event (such as browser `languagechange`) without
    /// marking an explicit override and without trusting a shared platform cache when this
    /// runtime has not yet recorded its own hour cycle.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub fn set_os_hour_cycle_event(&mut self, cycle: crate::HourCycle) -> bool {
        if self.system_hour_cycle_override { return false; }
        if self.system_hour_cycle == Some(cycle) { return false; }
        self.system_hour_cycle = Some(cycle);
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[inline]
    #[doc(hidden)] pub fn safe_area(&self) -> [f32; 4] {
        self.safe_area.unwrap_or_else(crate::runtime::cx::safe_area_insets)
    }

    #[doc(hidden)] pub fn set_safe_area(&mut self, insets: [f32; 4]) -> bool {
        let clean = insets.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let prev = self.safe_area();
        self.safe_area = Some(clean);
        if prev == clean { return false; }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[inline]
    #[doc(hidden)] pub fn keyboard_inset(&self) -> f32 { self.keyboard_inset.current() }

    #[inline]
    #[doc(hidden)] pub fn keyboard_inset_target(&self) -> f32 { self.keyboard_inset.target() }

    #[inline]
    #[doc(hidden)] pub fn keyboard_inset_animating(&self) -> bool { self.keyboard_inset.is_animating() }

    #[doc(hidden)] pub fn set_keyboard_inset(&mut self, points: f32) -> bool {
        if !self.keyboard_inset.set_immediate(points) { return false; }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }


    #[doc(hidden)] pub fn animate_keyboard_inset(
        &mut self,
        target: f32,
        duration_secs: f32,
        curve: crate::KeyboardCurve,
        reduced_motion: bool,
    ) -> bool {
        if !self.keyboard_inset.animate_to(target, duration_secs, curve, reduced_motion) {
            return false;
        }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[doc(hidden)] pub fn step_keyboard_inset(&mut self, dt_secs: f64, reduced_motion: bool) -> (bool, bool) {
        let (changed, landed_positive) = self.keyboard_inset.step(dt_secs, reduced_motion);
        if changed {
            self.languages_gen = self.languages_gen.wrapping_add(1);
        }
        (changed, landed_positive)
    }

    #[doc(hidden)] pub fn update_interactive_keyboard_inset(
        &mut self,
        y: f32,
        time: f64,
        view_h: f32,
        zoom: f32,
    ) -> bool {
        if !self.keyboard_inset.update_interactive(y, time, view_h, zoom) {
            return false;
        }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[doc(hidden)] pub fn end_interactive_keyboard_inset(
        &mut self,
        cancelled: bool,
        reduced_motion: bool,
    ) -> cx::keyboard_inset::InteractiveEndOutcome {
        let outcome = self.keyboard_inset.end_interactive(cancelled, reduced_motion);
        if outcome != cx::keyboard_inset::InteractiveEndOutcome::None {
            self.languages_gen = self.languages_gen.wrapping_add(1);
        }
        outcome
    }

    #[inline]
    #[doc(hidden)] pub fn display_features(&self) -> &[crate::DisplayFeature] {
        self.display_features.as_deref().unwrap_or_else(|| crate::runtime::cx::display_features::default_display_features())
    }

    #[doc(hidden)] pub fn set_display_features(&mut self, features: impl IntoIterator<Item = crate::DisplayFeature>) -> bool {
        if !crate::runtime::cx::display_features::update_slot(&mut self.display_features, features) { return false; }
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    /// Whether scroll bars currently overlay and fade out at rest (`true` for
    /// [`ScrollBars::WhenScrolling`](crate::ScrollBars::WhenScrolling), `false` for
    /// [`ScrollBars::Always`](crate::ScrollBars::Always), and [`Self::system_scroller_overlay`]
    /// for [`ScrollBars::Automatic`](crate::ScrollBars::Automatic); always `true` on iOS).
    #[inline]
    #[doc(hidden)] pub fn overlay_scroll_bars(&self) -> bool { self.scroll_bars.state.is_overlay() }

    #[inline]
    #[doc(hidden)] pub fn window_key(&self) -> Option<&str> { self.window_key.as_deref() }

    #[doc(hidden)] pub fn set_window_key(&mut self, key: Option<&str>) -> bool {
        if self.window_key.as_deref() == key { return false; }
        self.window_key = key.map(Rc::from);
        self.languages_gen = self.languages_gen.wrapping_add(1);
        true
    }

    #[inline]
    #[doc(hidden)] pub fn current_url(&self) -> Option<&str> { self.current_url.as_deref() }

    #[doc(hidden)] pub fn set_current_url(&mut self, url: Option<&str>) -> bool {
        let clean = url.filter(|u| !u.is_empty());
        if self.current_url.as_deref() == clean { return false; }
        self.current_url = clean.map(Rc::from);
        self.current_url_gen.set(self.current_url_gen.get().wrapping_add(1));
        true
    }

    #[doc(hidden)] pub fn set_current_url_rc(&mut self, url: Option<Rc<str>>) -> bool {
        let clean = url.filter(|u| !u.is_empty());
        if self.current_url.as_deref() == clean.as_deref() { return false; }
        self.current_url = clean;
        self.current_url_gen.set(self.current_url_gen.get().wrapping_add(1));
        true
    }
}

impl RuntimeCore {
    core_host_settings! { @call
        /// The key of the window hosting this runtime, reported by [`Cx::window_key`] and
        /// [`Tx::window_key`].
        pub fn window_key -> Option<&str>;
        /// The current browser page URL reported by [`Cx::current_url`], or `None` on native
        /// unless set via [`Self::set_current_url`].
        pub fn current_url -> Option<&str>;
        #[doc(hidden)] pub fn system_accent -> crate::SystemAccent;
        /// What [`Cx::system_text_scale`] currently reports (`1.0` by default in a headless runtime).
        #[doc(hidden)] pub fn system_text_scale -> f32;
        /// What [`Cx::system_hour_cycle`] currently reports.
        #[doc(hidden)] pub fn system_hour_cycle -> crate::HourCycle;
        /// What [`Cx::large_content_viewer_enabled`] currently reports (`false` by default).
        #[doc(hidden)] pub fn large_content_viewer_enabled -> bool;
        /// Current safe-area insets `[top, right, bottom, left]` in logical points: the host override
        /// set via [`Self::set_safe_area`], else browser insets on `wasm32`, else `[0.0; 4]`.
        #[doc(hidden)] pub fn safe_area -> [f32; 4];
        /// Current on-screen software keyboard bottom overlap in logical points (`0.0` when closed).
        pub fn keyboard_inset -> f32;
        /// Settled target of `keyboard_inset` while a keyboard animation is in flight.
        pub fn keyboard_inset_target -> f32;
        #[doc(hidden)] pub fn display_features -> &[crate::DisplayFeature];
        #[doc(hidden)] pub fn system_scroll_bars_state -> rune_core::system_prefs::SystemScrollBars;
    }

    core_host_settings! { @field
        /// Whether the host currently confirms full screen (`Cx::is_full_screen`).
        #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
        #[doc(hidden)] pub fn is_full_screen -> bool => full_screen;
        /// What [`Cx::window_backdrop`] currently reports.
        #[cfg_attr(not(all(target_os = "windows", feature = "windows-system-material")), allow(dead_code))]
        #[doc(hidden)] pub fn window_backdrop -> crate::WindowBackdrop => window_backdrop;
        #[cfg_attr(not(any(all(target_os = "windows", feature = "windows-system-material"), any(test, feature = "test-helpers"))), allow(dead_code))]
        #[doc(hidden)] pub fn renderer_kind -> crate::RendererKind => renderer_kind;
        /// Settled rendering tier backing this window (`None` while pending or unclassified),
        /// matching [`Cx::render_tier`](crate::Cx::render_tier).
        pub fn render_tier -> Option<crate::RenderTier> => render_tier;
        /// What [`Cx::system_contrast`] currently reports.
        #[cfg_attr(not(any(any(test, feature = "test-helpers"), target_os = "linux", all(target_os = "windows", feature = "windows-system-material"))), allow(dead_code))]
        #[doc(hidden)] pub fn system_contrast -> Option<crate::SystemContrast> => system_contrast;
        /// What [`Cx::system_increased_contrast`] currently reports.
        #[doc(hidden)] pub fn system_increased_contrast -> bool => system_increased_contrast;
        /// What [`Cx::bold_text`] currently reports.
        #[doc(hidden)] pub fn bold_text -> bool => system_bold_text;
        /// What [`Cx::button_shapes`] currently reports.
        #[doc(hidden)] pub fn button_shapes -> bool => system_button_shapes;
        /// What [`Cx::differentiate_without_color`] currently reports.
        #[doc(hidden)] pub fn differentiate_without_color -> bool => system_differentiate_without_color;
        /// What [`Cx::invert_colors`] currently reports.
        #[doc(hidden)] pub fn invert_colors -> bool => system_invert_colors;
        /// What [`Cx::natural_scrolling`] currently reports.
        #[doc(hidden)] pub fn natural_scrolling -> Option<bool> => natural_scrolling;
        /// The last stored [`crate::WindowManagerState`].
        #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
        #[doc(hidden)] pub fn window_manager_state -> crate::WindowManagerState => wm_state;
    }

    core_host_settings! { @dirty_void
        /// Sets what [`Cx::window_key`] and [`Tx::window_key`] report; a change re-runs the view
        /// and its memos.
        pub fn set_window_key(key: Option<&str>);
        /// Sets what [`Cx::current_url`] and [`Self::current_url`] report; a change re-runs the
        /// view and any memos that read it. Empty strings normalize to `None`.
        pub fn set_current_url(url: Option<&str>);
        /// What [`Cx::titlebar_inset`] reports. Native macOS windows set it from AppKit's buttons on
        /// every resize, full screen included; a change re-runs the view.
        pub fn set_titlebar_inset(points: f32);
        /// What [`Cx::is_maximized`] and [`Tx::window_maximized`] report. Native windows set it from confirmed OS window state
        /// on create, resize, scale change, and focus; a change re-runs the view and its memos.
        pub fn set_maximized(maximized: bool);
        /// What [`Cx::is_full_screen`] reports. On macOS this flips at the start of the Space
        /// transition (`WillEnter` / `WillExit`) and reconciles on completion or failure; on Windows
        /// and Linux it updates from confirmed OS window state; on web it updates from
        /// `fullscreenchange`. A change re-runs the view and its memos.
        pub fn set_full_screen(full_screen: bool);
        /// What [`Cx::has_native_menubar`] reports; a change re-runs the view and its memos.
        pub fn set_has_native_menubar(has_native_menubar: bool);
        /// What [`Cx::window_backdrop`] reports. Native hosts set it only after the OS confirms the
        /// backdrop is active; a change re-runs the view and its memos.
        pub fn set_window_backdrop(backdrop: crate::WindowBackdrop);
        /// Sets whether `backdrop` is reported supported by [`Cx::window_backdrop_supported`] for
        /// headless tests or hosts; a change re-runs the view and its memos. `WindowBackdrop::None` is
        /// always supported and ignores changes.
        pub fn set_window_backdrop_supported(backdrop: crate::WindowBackdrop, supported: bool);
        /// Replaces the entire supported-backdrop bitmask atomically; a change re-runs the view and
        /// its memos.
        #[cfg_attr(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), any(test, feature = "test-helpers"))), allow(dead_code))]
        #[doc(hidden)] pub fn set_window_backdrop_supported_mask(mask: u8);
        #[cfg_attr(not(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")), any(test, feature = "test-helpers"))), allow(dead_code))]
        #[doc(hidden)] pub fn set_backdrop_opaque_fallback(fallback: bool);
        pub fn set_system_accent(accent: crate::SystemAccent);
        /// Sets the safe-area insets `[top, right, bottom, left]` in logical points reported by
        /// [`Cx::safe_area`] and used for [`El::on_edge_drag`] bands. Negative or non-finite values
        /// clamp to `0.0`. A change re-runs the view and its memos.
        pub fn set_safe_area(insets: [f32; 4]);
        pub fn set_display_features(features: impl IntoIterator<Item = crate::DisplayFeature>);
        #[doc(hidden)] pub fn set_system_scroll_bars_state(next: rune_core::system_prefs::SystemScrollBars);
        /// What [`Cx::scroll_bars`] reports. Native macOS windows set it from `AppleShowScrollBars` and
        /// `NSPreferredScrollerStyleDidChangeNotification`, and native Windows windows set it from
        /// `UISettings.AutoHideScrollBars` (`DynamicScrollbars` fallback); a change re-runs the view
        /// and its memos.
        /// Headless runs default to [`ScrollBars::WhenScrolling`](crate::ScrollBars::WhenScrolling).
        pub fn set_system_scroll_bars(bars: crate::ScrollBars);
        /// Whether the connected pointing device prefers overlay scroll bars under
        /// [`ScrollBars::Automatic`](crate::ScrollBars::Automatic) (`true` for a trackpad or touch
        /// surface, `false` for a mouse). Headless runs default to `true`.
        pub fn set_system_scroller_overlay(overlay: bool);
        /// Whether a click in a scroll bar's track jumps to the spot clicked (`true`) or pages toward
        /// it (`false`), as [`crate::system_scroller_jumps`] reports. Native macOS windows set it from
        /// `AppleScrollerPagingBehavior`; headless runs default to paging. A change re-runs the view.
        pub fn set_system_scroller_jumps(jumps: bool);
    }

    /// Opts this live web runtime into mirroring the shared thread-local live page URL cell and
    /// immediately seeds `current_url` from it when present.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn enable_live_page_url(&mut self) {
        self.host.syncs_live_page_url = true;
        self.host.live_url_gen = crate::runtime::host_hooks::live_page_url_gen().wrapping_sub(1);
        self.sync_live_page_url();
    }

    /// Synchronizes `host.current_url` from the shared live browser page URL cell when a
    /// programmatic `web::push_url` / `web::replace_url` (including reentrant calls inside a
    /// handler while `Running` is borrowed) advanced the thread-local generation.
    #[inline]
    #[doc(hidden)] pub fn sync_live_page_url(&mut self) -> bool {
        if !self.host.syncs_live_page_url {
            return false;
        }
        let url_gen = crate::runtime::host_hooks::live_page_url_gen();
        if self.host.live_url_gen == url_gen {
            return false;
        }
        self.host.live_url_gen = url_gen;
        let Some(live) = crate::runtime::host_hooks::live_page_url() else {
            return false;
        };
        if self.host.set_current_url_rc(Some(live)) {
            self.commit.dirty = true;
            return true;
        }
        false
    }

    /// Synchronizes `host.current_url` to a programmatic URL update (`href`) and advances
    /// `live_url_gen` when `href` matches the shared live URL cell. Returns `true` when
    /// `current_url` changed.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn sync_programmatic_url(&mut self, href: &str) -> bool {
        let changed = self.host.set_current_url(Some(href));
        if self.host.syncs_live_page_url
            && crate::runtime::host_hooks::live_page_url().as_deref() == Some(href)
        {
            self.host.live_url_gen = crate::runtime::host_hooks::live_page_url_gen();
        }
        if changed {
            self.commit.dirty = true;
        }
        changed
    }

    core_host_settings! { @dirty_bool
        /// What [`Cx::system_contrast`] reports. Native Windows windows set it from the system's
        /// contrast theme as they open and when it changes; headless runs keep None.
        /// Returns whether the stored contrast changed.
        pub fn set_system_contrast(contrast: Option<crate::SystemContrast>);
        /// What [`Cx::system_increased_contrast`] reports. Native windows and web hosts set it from
        /// the system as they open, gain focus, and when its contrast setting changes; headless runs
        /// keep false. Returns whether the stored value changed.
        pub fn set_system_increased_contrast(on: bool);
        /// What [`Cx::system_reduced_transparency`] reports. Native windows and the web set it from
        /// the system as they open, gain focus, and when display options change; headless runs keep
        /// false. Returns whether the stored preference changed.
        pub fn set_system_reduced_transparency(reduced: bool);
        /// Returns whether the stored reduced-motion preference changed.
        pub fn set_system_reduced_motion(reduced: bool);
        /// Sets what [`Cx::natural_scrolling`] reports; a change marks the view dirty and invalidates memos.
        pub fn set_natural_scrolling(enabled: Option<bool>);
        /// Sets what [`Cx::bold_text`] reports; a change marks the view dirty and invalidates memos.
        pub fn set_bold_text(enabled: bool);
        /// Sets what [`Cx::button_shapes`] reports; a change marks the view dirty and invalidates memos.
        pub fn set_button_shapes(enabled: bool);
        /// Sets what [`Cx::differentiate_without_color`] reports; a change marks the view dirty and invalidates memos.
        pub fn set_differentiate_without_color(enabled: bool);
        /// Sets what [`Cx::invert_colors`] reports; a change marks the view dirty and invalidates memos.
        pub fn set_invert_colors(enabled: bool);
        /// What [`Cx::system_text_scale`] reports. Native and web hosts set it from the OS or
        /// browser's text-size preference and update it when that setting changes; a change re-runs
        /// the view and its memos. Non-finite or non-positive values fall back to `1.0`; positive
        /// values clamp to `0.25..=5.0`. Returns whether the stored scale changed.
        pub fn set_system_text_scale(scale: f32);
        /// What [`Cx::large_content_viewer_enabled`] reports. Live on iOS from
        /// `UILargeContentViewerInteraction.isEnabled`; `false` on non-iOS platforms and
        /// headless runs unless set here. A change re-runs the view and its memos.
        /// Returns whether the stored value changed.
        pub fn set_large_content_viewer_enabled(enabled: bool);
        /// Sets the preferred language list reported by [`Cx::system_languages`] and [`Cx::locale`],
        /// as BCP 47 tags in preference order. Empty and duplicate tags are dropped. A change re-runs
        /// the view and its memos. Returns whether the normalized language list changed.
        pub fn set_languages(languages: Vec<String>);
        /// Overrides the 12/24-hour clock preference reported by [`Cx::system_hour_cycle`] and
        /// [`Cx::uses_24_hour_time`]. A change re-runs the view and its memos. Returns whether the
        /// stored hour cycle changed.
        pub fn set_system_hour_cycle(cycle: crate::HourCycle);
        /// Sets the window-scoped settled rendering tier reported by [`Cx::render_tier`] and
        /// [`Self::render_tier`] (`None` while pending or unclassified). A real transition marks the
        /// view dirty and bumps memo environment inputs once; re-setting the same value is a no-op.
        /// Returns whether the stored tier changed.
        pub fn set_render_tier(tier: Option<crate::RenderTier>);
    }

    #[doc(hidden)] pub fn window_key_rc(&self) -> Option<Rc<str>> { self.host.window_key.clone() }

    /// Updates [`Cx::keep_awake`] and marks the view dirty when it changes; returns `true`
    /// when the state changed.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_keep_awake(&mut self, keep_awake: bool) -> bool {
        if self.host.keep_awake == keep_awake { return false; }
        self.host.keep_awake = keep_awake;
        self.commit.dirty = true;
        true
    }

    /// Current per-screen mobile system chrome preferences ([`SystemChrome::default()`] until configured).
    #[inline]
    #[doc(hidden)] pub fn system_chrome(&self) -> crate::SystemChrome {
        self.host.system_chrome.current().copied().unwrap_or_default()
    }

    /// Seeds initial [`SystemChrome`] preferences at host creation without queueing a change.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android"), allow(dead_code))]
    #[doc(hidden)] pub fn seed_system_chrome(&mut self, chrome: crate::SystemChrome) {
        self.host.system_chrome.seed(chrome);
        self.host.system_chrome_cell.set(self.system_chrome());
    }

    /// Updates [`Cx::system_chrome`] and latches the pending host update; returns `true` when
    /// the stored preferences changed.
    #[doc(hidden)] pub fn set_system_chrome(&mut self, chrome: crate::SystemChrome) -> bool {
        if self.system_chrome() == chrome { return false; }
        self.host.system_chrome.set(chrome);
        self.host.system_chrome_cell.set(chrome);
        self.commit.dirty = true;
        true
    }

    /// Takes a pending [`SystemChrome`] change queued via `Tx` or `set_system_chrome`, if any.
    #[cfg_attr(not(any(target_os = "ios", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn take_system_chrome_change(&mut self) -> Option<crate::SystemChrome> {
        self.host.system_chrome.take_change().copied()
    }

    pub fn set_system_dark(&mut self, dark: bool) {
        if dark != self.env.system_dark {
            self.env.system_dark = dark;
            self.commit.dirty = true;
        }
    }

    /// Effective [`ColorScheme`](crate::ColorScheme) for this window given an app-wide `app`
    /// scheme: a CLI `--theme` override wins, otherwise an explicit per-window `Light`/`Dark`
    /// overrides `app`, and `System` inherits `app`.
    #[inline]
    #[doc(hidden)] pub fn effective_color_scheme_with_app(&self, app: crate::ColorScheme) -> crate::ColorScheme {
        self.host.theme_override.unwrap_or_else(|| self.host.color_scheme.effective_for_window(app))
    }

    /// Effective [`ColorScheme`](crate::ColorScheme) for this window against the process-wide
    /// app scheme (`AppHandle::set_color_scheme`).
    #[inline] #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn effective_color_scheme(&self) -> crate::ColorScheme {
        self.effective_color_scheme_with_app(crate::runtime::host_hooks::app_color_scheme())
    }

    /// Whether native pop-up menus, system tooltips, and system-styled drag labels should draw
    /// dark for this window given an app-wide `app` scheme: matches an opaque root fill
    /// (`backdrop_dark`) when present, otherwise honors the window's effective
    /// [`ColorScheme`](crate::ColorScheme) before falling back to `env.system_dark`.
    #[inline]
    #[doc(hidden)] pub fn surface_dark_with_app(&self, app: crate::ColorScheme) -> bool {
        self.effective_color_scheme_with_app(app).surface_dark(self.backdrop_dark(), self.env.system_dark)
    }

    /// Like [`Self::surface_dark_with_app`], reading the process-wide app scheme.
    #[inline]
    #[doc(hidden)] pub fn surface_dark(&self) -> bool {
        self.surface_dark_with_app(crate::runtime::host_hooks::app_color_scheme())
    }

    /// Whether `backdrop` is currently reported supported by [`Cx::window_backdrop_supported`].
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn window_backdrop_supported(&self, backdrop: crate::WindowBackdrop) -> bool {
        backdrop.is_supported_in(self.host.window_backdrop_supported)
    }

    /// Sets what [`Cx::native_view_under_supported`] reports; a change re-runs the view, its
    /// memos, and forces a fresh paint so runtime-gated `El::native_view_under` draws update.
    #[inline]
    pub fn set_native_view_under_supported(&mut self, supported: bool) {
        if self.host.set_native_view_under_supported(supported) {
            self.commit.dirty = true;
            crate::runtime::hooks::paint::set_keep_off_once(&mut self.paint);
        }
    }

    /// Whether `El::native_view_under` is currently reported supported on this window.
    #[inline]
    #[doc(hidden)] pub fn native_view_under_supported(&self) -> bool {
        self.host.native_view_under_supported
    }

    /// What [`Cx::renderer_kind`] reports; a change re-runs the view and its memos. The image
    /// atlas follows it: the CPU painter reads the atlas's own page copies (`Backing::Cpu`), which
    /// the GPU drops (`Backing::Gpu`), so a window that falls back to the CPU gets them again.
    #[inline]
    pub fn set_renderer_kind(&mut self, kind: crate::RendererKind) {
        if self.host.set_renderer_kind(kind) {
            self.commit.dirty = true;
            self.text.atlas.resident_caches.clear();
        }
        if kind.is_cpu() {
            self.images.set_gpu_device_key(None);
            self.images.set_backing(crate::pixels::Backing::Cpu);
        } else {
            self.images.set_backing(crate::pixels::Backing::Gpu);
        }
    }

    /// Tab visits every control when on, else only text fields and lists, like macOS with
    /// Keyboard navigation (Full Keyboard Access) off. Native windows follow the system setting.
    pub fn set_full_keyboard_access(&mut self, on: bool) { self.kbd.full_keyboard_access = on; }

    /// Tab visits every control whatever [`Runtime::set_full_keyboard_access`] says
    /// (`App::tab_visits_controls`).
    pub fn set_tab_visits_controls(&mut self, on: bool) { self.kbd.tab_visits_controls = on; }

    /// Overrides the [`KeyPlatform`](crate::KeyPlatform) used by this runtime for chord matching
    /// (`Chord::matches_tx`, `Keybind::matches_tx`), built-in text editing and caret-browsing
    /// shortcuts, clipboard paste detection, and keymaps without an explicit
    /// [`Keymap::platform`](crate::Keymap::platform) override. Defaults to
    /// [`KeyPlatform::current()`](crate::KeyPlatform::current).
    pub fn set_key_platform(&mut self, platform: crate::KeyPlatform) {
        if self.kbd.key_platform != platform {
            self.kbd.key_platform = platform;
            if self.kbd.keymap.reads_context() {
                self.commit.dirty = true;
            }
        }
    }

    /// The [`KeyPlatform`](crate::KeyPlatform) currently active for this runtime (defaults to
    /// [`KeyPlatform::current()`](crate::KeyPlatform::current)).
    #[inline]
    pub fn key_platform(&self) -> crate::KeyPlatform { self.kbd.key_platform }

    /// Platform caret blink timing (on/off seconds), or `None` when OS disables blinking.
    #[inline]
    #[doc(hidden)] pub fn set_system_caret_blink(&mut self, timing: Option<crate::platform::caret_blink::CaretBlinkTiming>) -> bool {
        let changed = self.host.set_system_caret_blink(timing);
        if changed {
            if timing.is_none() { self.edit.caret_blink.deactivate(); }
            if self.focused_input().is_some() || self.caret_browsing_focused_host().is_some() || self.shared_popup_owns_focus() {
                self.commit.dirty = true;
            }
        }
        changed
    }

    /// Re-samples Windows preferred languages only when `WM_SETTINGCHANGE` (`"Intl"`) bumped the
    /// generation and the app has already read (or previously synced) OS languages without an
    /// explicit [`Self::set_languages`] override.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_languages_if_changed(&mut self) -> bool {
        let current_gen = crate::runtime::host_hooks::languages_setting_gen();
        if current_gen == self.host.languages_setting_gen { return false; }
        self.host.languages_setting_gen = current_gen;
        if self.host.system_languages_override
            || (self.host.system_languages.is_none() && !crate::runtime::host_hooks::languages_is_cached())
        {
            return false;
        }
        self.sync_os_languages_with(crate::runtime::host_hooks::system_languages)
    }

    #[cfg(any(any(test, feature = "test-helpers"), target_os = "windows", target_os = "android"))]
    #[doc(hidden)] pub fn sync_os_languages_with(&mut self, read: impl FnOnce() -> Vec<String>) -> bool {
        if self.host.system_languages_override { return false; }
        let changed = self.host.set_os_languages(read());
        if changed { self.commit.dirty = true; }
        changed
    }

    /// Updates the OS-derived 12/24-hour preference unless overridden via
    /// [`Self::set_system_hour_cycle`]. Marks the runtime dirty only when the effective value
    /// changed.
    #[inline]
    #[doc(hidden)] pub fn sync_os_hour_cycle(&mut self, cycle: crate::HourCycle) -> bool {
        if self.host.system_hour_cycle_override { return false; }
        let changed = self.host.set_os_hour_cycle(cycle);
        if changed { self.commit.dirty = true; }
        changed
    }

    /// Applies a live OS hour-cycle change event (such as browser `languagechange`) unless
    /// overridden via [`Self::set_system_hour_cycle`]. Unlike [`Self::sync_os_hour_cycle`], an
    /// unseeded runtime always treats the first delivered event as a transition so updating a
    /// process-wide cache can never swallow it.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn apply_os_hour_cycle_event(&mut self, cycle: crate::HourCycle) -> bool {
        if self.host.system_hour_cycle_override { return false; }
        let changed = self.host.set_os_hour_cycle_event(cycle);
        if changed { self.commit.dirty = true; }
        changed
    }

    /// Samples Windows' 12/24-hour time format and records the current `WM_SETTINGCHANGE`
    /// (`"Intl"`) generation.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_hour_cycle(&mut self) -> bool {
        self.host.hour_cycle_setting_gen = crate::runtime::host_hooks::hour_cycle_setting_gen();
        if self.host.system_hour_cycle_override { return false; }
        self.sync_os_hour_cycle(crate::runtime::host_hooks::current_hour_cycle())
    }

    /// Re-samples Windows' 12/24-hour time format only when `WM_SETTINGCHANGE` (`"Intl"`)
    /// bumped the generation and no explicit [`Self::set_system_hour_cycle`] override is active.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_hour_cycle_if_changed(&mut self) -> bool {
        let current_gen = crate::runtime::host_hooks::hour_cycle_setting_gen();
        if current_gen == self.host.hour_cycle_setting_gen { return false; }
        self.host.hour_cycle_setting_gen = current_gen;
        if self.host.system_hour_cycle_override { return false; }
        self.sync_os_hour_cycle(crate::runtime::host_hooks::current_hour_cycle())
    }

    /// Sets the bottom overlap of an on-screen software keyboard in logical points reported by
    /// [`Cx::keyboard_inset`]. Kept separate from [`Self::set_safe_area`] so edge-drag bands stay
    /// unaffected. Negative or non-finite values clamp to `0.0`. A change re-runs the view and
    /// its memos, and scrolls a focused text field into view above the keyboard when positive.
    pub fn set_keyboard_inset(&mut self, points: f32) {
        if self.host.set_keyboard_inset(points) {
            self.commit.dirty = true;
            if self.host.keyboard_inset() > 0.0 { self.edit.caret_follow = true; }
        }
    }

    /// What [`Cx::decoration_mode`], [`Cx::tiled_edges`], and [`Cx::window_actions`] report.
    /// Updates the stored state and marks the runtime dirty when it changed and the last
    /// committed view read any of those accessors. Returns whether the runtime was dirtied.
    #[inline]
    #[doc(hidden)] pub fn sync_window_manager_state(&mut self, state: crate::WindowManagerState) -> bool {
        if !self.host.set_window_manager_state(state) || !self.host.wm_state_read { return false; }
        self.commit.dirty = true;
        true
    }

    /// What [`Cx::decoration_mode`], [`Cx::tiled_edges`], and [`Cx::window_actions`] report.
    #[inline]
    pub fn set_window_manager_state(&mut self, state: crate::WindowManagerState) {
        let _ = self.sync_window_manager_state(state);
    }

    /// What [`Cx::touch_controls`] reports natively (`false` in headless runs until touch input or
    /// [`Self::set_touch_controls`] changes it).
    #[inline]
    #[doc(hidden)] pub fn touch_controls(&self) -> bool { self.host.primary_pointer.touch_controls() }

    /// Updates the window's native primary pointer mode (`Cx::touch_controls` and `Cx::hover_none`),
    /// dirtying the view only when it changed and the last committed view read either accessor.
    /// Returns whether the runtime was dirtied.
    #[inline]
    #[doc(hidden)] pub fn sync_primary_pointer(&mut self, pointer: cx::PrimaryPointer) -> bool {
        if !self.host.set_primary_pointer(pointer) || !self.host.primary_pointer_read { return false; }
        self.commit.dirty = true;
        true
    }

    /// Reconciles an OS tablet/slate-mode posture probe (`true` when Windows reports slate mode
    /// or a ready touchscreen without a mouse). Updates the window's primary pointer on the initial
    /// sample or when the posture actually transitions, so focus changes on hybrid touchscreen
    /// laptops preserve live touch vs. mouse mode.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_system_tablet_mode(&mut self, tablet: bool) -> bool {
        let prev = self.host.system_tablet_mode;
        self.host.system_tablet_mode = Some(tablet);
        if prev == Some(tablet) { return false; }
        let target = if tablet { cx::PrimaryPointer::Touch } else { cx::PrimaryPointer::Hover };
        self.sync_primary_pointer(target)
    }

    /// Samples Windows tablet/slate posture and records the current `WM_SETTINGCHANGE` generation.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_tablet_mode(&mut self) -> bool {
        self.host.tablet_setting_gen = crate::runtime::host_hooks::win32_tablet_setting_gen();
        self.sync_system_tablet_mode(crate::runtime::host_hooks::win32_system_tablet_mode()) | self.sync_windows_keyboard_cues()
    }

    /// Re-samples Windows tablet/slate posture only when `WM_SETTINGCHANGE` bumped the generation.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn sync_windows_tablet_mode_if_changed(&mut self) -> bool {
        let current_gen = crate::runtime::host_hooks::win32_tablet_setting_gen();
        if current_gen == self.host.tablet_setting_gen { return false; }
        self.host.tablet_setting_gen = current_gen;
        self.sync_system_tablet_mode(crate::runtime::host_hooks::win32_system_tablet_mode()) | self.sync_windows_keyboard_cues()
    }

    /// Sets whether [`Cx::touch_controls`] (and [`Cx::hover_none`]) report coarse touch controls
    /// natively. A change re-runs the view and its memos.
    #[inline]
    pub fn set_touch_controls(&mut self, touch: bool) -> bool {
        let pointer = if touch { cx::PrimaryPointer::Touch } else { cx::PrimaryPointer::Hover };
        let changed = self.host.set_primary_pointer(pointer);
        if changed { self.commit.dirty = true; }
        changed
    }
}
