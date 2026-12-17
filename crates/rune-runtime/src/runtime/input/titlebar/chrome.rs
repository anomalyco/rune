//! The window's chrome over a custom titlebar: what `Cx::chrome_insets` reports, the Windows
//! caption buttons, the chrome a run without a window draws for `App::titlebar`, and the
//! titlebar requests the shell takes.
use super::*;

impl RuntimeCore {
    /// What [`Cx::chrome_insets`] reports. Native windows set it from their controls on every
    /// resize, full screen included; a change re-runs the view and its memos.
    pub fn set_chrome_insets(&mut self, insets: crate::ChromeInsets) {
        let insets = insets.with_top(insets.top);
        if insets != self.host.titlebar.insets {
            self.host.titlebar.insets = insets;
            self.commit.dirty = true;
        }
    }

    pub fn chrome_insets(&self) -> crate::ChromeInsets {
        self.host.titlebar.insets
    }

    /// Sets the revealed macOS full-screen menu bar and titlebar height in window points reported
    /// by [`Cx::full_screen_top_inset`] and `Cx::chrome_insets().top`. Negative and non-finite
    /// values clamp to `0.0`. A change re-runs the view and its memos.
    pub fn set_full_screen_top_inset(&mut self, points: f32) {
        let next = self.host.titlebar.insets.with_top(points);
        if next != self.host.titlebar.insets {
            self.host.titlebar.insets = next;
            self.commit.dirty = true;
        }
    }

    pub fn full_screen_top_inset(&self) -> f32 {
        self.host.titlebar.insets.top
    }

    /// The caption buttons to draw over the view, and their hover and press state; `None`
    /// draws none. A change re-runs the view.
    #[doc(hidden)] pub fn set_caption(&mut self, caption: Option<crate::titlebar::Caption>) {
        if caption == self.host.titlebar.caption { return; }
        if matches!(
            (self.host.titlebar.caption, caption),
            (Some(before), Some(after)) if before.state != after.state
        ) {
            self.frame.pending.asked_motion = true;
        }
        self.host.titlebar.caption = caption;
        self.commit.dirty = true;
    }

    /// Whether own-frame caption buttons default to white symbols (`true`, dark) or black symbols
    /// (`false`, light) given an app-wide `app` scheme: CLI `--theme` wins, then per-window
    /// `ColorScheme`, then `app`, and finally `env.system_dark`.
    #[inline]
    #[doc(hidden)] pub fn caption_dark_with_app(&self, app: crate::ColorScheme) -> bool {
        self.effective_color_scheme_with_app(app).is_dark(self.env.system_dark)
    }

    /// Like [`Self::caption_dark_with_app`], reading the process-wide app scheme.
    #[inline]
    #[doc(hidden)] pub fn caption_dark(&self) -> bool {
        self.caption_dark_with_app(crate::runtime::host_hooks::app_color_scheme())
    }

    /// Updates the stored per-window [`ColorScheme`](crate::ColorScheme) and marks the view dirty
    /// when own-frame caption buttons are active and their resolved default polarity flips.
    /// Returns `true` when the view was dirtied.
    #[inline]
    #[doc(hidden)] pub fn set_color_scheme(&mut self, scheme: crate::ColorScheme) -> bool {
        let before = self.caption_dark();
        self.host.set_color_scheme(scheme);
        if self.host.titlebar.caption.is_some() && self.caption_dark() != before {
            self.commit.dirty = true;
            return true;
        }
        false
    }

    /// Marks the view dirty when own-frame caption buttons are active so an external scheme change
    /// (such as `AppHandle::set_color_scheme`) repaints default caption symbols immediately.
    #[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios"), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn dirty_caption_for_scheme_change(&mut self) -> bool {
        if self.host.titlebar.caption.is_some() {
            self.commit.dirty = true;
            return true;
        }
        false
    }

    /// Stores the window's configured [`crate::ResizeEdges`] policy and borderless flag.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_resize_edges_config(&mut self, policy: crate::ResizeEdges, borderless: bool) {
        self.host.titlebar.resize_edges_policy = policy;
        self.host.titlebar.resize_edges_borderless = borderless;
    }

    /// The window's configured [`crate::ResizeEdges`] policy and borderless flag.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(dead_code))]
    #[doc(hidden)] pub fn resize_edges_config(&self) -> (crate::ResizeEdges, bool) {
        (self.host.titlebar.resize_edges_policy, self.host.titlebar.resize_edges_borderless)
    }

    /// Interior resize bands drawn over the view for Wayland `DecorationMode::Server` windows;
    /// `None` omits the frame wrapper. A change re-runs the view.
    #[cfg_attr(not(any(any(test, feature = "test-helpers"), all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn set_server_resize_edges(&mut self, edges: Option<crate::titlebar::linux::Sides>) {
        if edges == self.host.titlebar.server_resize_edges { return; }
        self.host.titlebar.server_resize_edges = edges;
        self.commit.dirty = true;
    }

    /// Sets whether and when a secondary click on a bare `.window_drag()` region opens the
    /// window menu.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn set_window_menu_trigger(&mut self, trigger: WindowMenuTrigger) {
        self.host.titlebar.window_menu_trigger = trigger;
    }

    /// What a run without a window reports and draws for `App::titlebar` on this platform, as
    /// its window would at rest: `Cx::titlebar_inset`, `Cx::chrome_insets` and the caption
    /// buttons. Returns the frame the headless traffic-light checks see.
    #[doc(hidden)] pub fn headless_chrome(&mut self, chrome: crate::app::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool) -> crate::app::Chrome {
        self.headless_chrome_with(chrome, titlebar, borderless, crate::labels::rtl())
    }

    #[doc(hidden)] pub fn headless_chrome_with(&mut self, chrome: crate::app::Chrome, titlebar: Option<crate::Titlebar>, borderless: bool, rtl: bool) -> crate::app::Chrome {
        let titlebar = titlebar.filter(|_| !borderless);
        self.host.titlebar.headless = titlebar.map(|t| (chrome, t));
        let titlebar = titlebar.map(|t| self.host.titlebar.set.over(t));
        // A borderless window has no title bar and no traffic lights, even under `Chrome::DEFAULT`
        // or explicit `Chrome::traffic_lights`. Headless `--chrome` models macOS traffic lights on
        // every platform, so `App::titlebar` (and `Cx::set_titlebar` / `Cx::titlebar_height`)
        // resolves through `Titlebar::mac_chrome` everywhere.
        let chrome = if borderless {
            crate::app::Chrome { full_size_content: false, traffic_lights: None, ..chrome }
        } else {
            match titlebar {
                Some(t) if !t.has_controls() => crate::app::Chrome { full_size_content: false, traffic_lights: None, drag_regions: true },
                Some(t) => t.mac_chrome(chrome),
                None => chrome,
            }
        };
        self.host.titlebar.headless_chrome = chrome;
        let inset = chrome.titlebar_inset();
        self.set_titlebar_inset(inset);
        let caption = titlebar.filter(|_| cfg!(target_os = "windows")).map(|t| {
            let mut caption = crate::titlebar::Caption::new(t.height());
            caption.hidden = !t.has_controls();
            caption.mirrored = rtl;
            caption
        });
        let height = titlebar.filter(|_| cfg!(any(target_os = "macos", target_os = "windows"))).map_or(0.0, |t| t.height());
        let lights = if cfg!(target_os = "macos") { inset } else { 0.0 };
        let buttons = caption.map_or(0.0, |c| c.width(self.env.scale));
        // The traffic lights' room is on the right in a right-to-left app on macOS, as the
        // caption buttons' is on the left on Windows.
        let (leading, trailing) = if rtl { (0.0, lights) } else { (lights, 0.0) };
        let (leading, trailing) = if caption.is_some_and(|c| c.mirrored) { (leading + buttons, trailing) } else { (leading, trailing + buttons) };
        let top = self.host.titlebar.insets.top;
        self.set_chrome_insets(crate::ChromeInsets::new(leading, trailing, height).with_top(top));
        self.set_caption(caption);
        chrome
    }

    /// Takes a `Tx::toggle_maximized`, for the shell to carry out.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_toggle_maximized(&mut self) -> bool {
        std::mem::take(&mut self.host.titlebar.toggle_maximized)
    }

    /// Takes a `Tx::toggle_full_screen` or `Tx::set_full_screen`, for the shell to carry out.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_full_screen_request(&mut self) -> Option<crate::el::FullScreenRequest> {
        self.host.titlebar.full_screen.take()
    }

    /// The window menu a secondary click on a drag region or an unclaimed Alt+Space asked for,
    /// for the shell to open.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_window_menu(&mut self) -> Option<WindowMenu> {
        self.host.titlebar.window_menu.take()
    }

    /// Alt+Space no handler took opens the window menu (`Unhandled::WindowMenu`).
    #[doc(hidden)] pub fn request_window_menu(&mut self) {
        self.host.titlebar.window_menu = Some(WindowMenu::Keyboard);
    }

    /// The resolved macOS chrome last computed by `headless_chrome`, updated whenever the view
    /// changes its titlebar (`Cx::set_titlebar`, `Cx::titlebar_height`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn headless_chrome_current(&self) -> crate::app::Chrome {
        self.host.titlebar.headless_chrome
    }

    /// `Cx::set_titlebar` and `Cx::titlebar_height`, as the last view set them; empty keeps
    /// `App::titlebar`'s.
    #[doc(hidden)] pub fn titlebar_set(&self) -> crate::titlebar::TitlebarSet {
        self.host.titlebar.set
    }

    /// Notes the titlebar a view set. A run without a window draws it at once; a window's shell
    /// resizes its frame and moves the traffic lights (`take_titlebar_changed`).
    #[doc(hidden)] pub fn set_titlebar(&mut self, set: crate::titlebar::TitlebarSet) {
        if set == self.host.titlebar.set { return; }
        self.host.titlebar.set = set;
        self.host.titlebar.set_changed = true;
        if let Some((chrome, titlebar)) = self.host.titlebar.headless {
            self.headless_chrome(chrome, Some(titlebar), false);
        }
    }

    /// Whether the titlebar the view set changed since the shell last asked.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_titlebar_changed(&mut self) -> bool {
        std::mem::take(&mut self.host.titlebar.set_changed)
    }
}
