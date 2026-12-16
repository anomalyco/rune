use crate::Chrome;

/// The app draws its own titlebar across the top of the window, `height` points tall
/// (`App::titlebar`, `WindowSpec::titlebar`). Plain data, the same on every platform:
///
/// - **macOS:** a full-size content view under a transparent titlebar, `.window_drag()`
///   regions only (`Chrome::drag_regions`), and the traffic lights centred in the band unless
///   `Chrome::traffic_lights` places them.
/// - **Windows:** no native title bar. The window keeps its resize edges, Aero Snap, the snap
///   layouts flyout over maximize (Windows 11), the window menu (Alt+Space, or a right-click on
///   a `.window_drag()` region) and its animations; Rune draws the three caption buttons over
///   the trailing edge at the band's height, as Electron's `titleBarOverlay` does.
/// - **Linux on Wayland, where the compositor draws no window frame (GNOME):** no title bar
///   either, in place of the grey bar winit would draw above the app's. Rune draws the caption
///   buttons the desktop's button layout names (GNOME's default, `appmenu:close`, is close
///   alone; a layout on the left puts them there) as round buttons in the band, and the window
///   resizes from a band just inside its edges. `.window_drag()` regions move it, maximize it on
///   a double click and open the compositor's window menu on a right click. While floating, Rune
///   rounds all four corners at 10 pt and outlines the perimeter with a 1 pt hairline border;
///   maximizing, tiling, or entering full screen squares the corners and removes the border.
/// - **Linux on X11, and Wayland compositors that draw the frame themselves (KDE, Sway,
///   Hyprland, niri):** the native frame stays and [`ChromeInsets`] is zero by default. Set
///   [`Self::own_frame`] to `true` when creating the window to suppress native decorations and
///   draw Rune's own frame there too. `RUNE_LINUX_FRAME=0` keeps the native/winit frame
///   whatever the app asks, and `RUNE_LINUX_FRAME=1` draws Rune's frame on both Wayland and X11.
///
/// `Cx::titlebar_height` changes the height while the app runs, as a UI zoom does, and
/// `Cx::set_titlebar` the whole titlebar, as a switch between layouts does (without switching an
/// open window between native and Rune-drawn frames on Linux). A borderless window has no
/// titlebar to replace, and ignores it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Titlebar {
    height: f32,
    traffic_lights: Option<(f32, f32)>,
    controls: bool,
    own_frame: bool,
}

impl Titlebar {
    /// A caption button's width in points: Windows' and Electron's 46.
    pub const CAPTION_BUTTON_WIDTH: f32 = 46.0;

    pub const fn new(height: f32) -> Self {
        Self { height, traffic_lights: None, controls: true, own_frame: false }
    }

    /// macOS: the close button's top-left, in points from the window's top-left, for this
    /// titlebar (Electron's `trafficLightPosition`), in place of `Chrome::traffic_lights` and
    /// the band's middle. Ignored elsewhere and in full screen.
    pub const fn traffic_lights(mut self, x: f32, y: f32) -> Self {
        self.traffic_lights = Some((x, y));
        self
    }

    /// Whether the window shows its own caption controls over the titlebar: traffic lights on
    /// macOS and the minimize/maximize/close buttons on Windows. Defaults to `true`.
    ///
    /// When `false`, Windows still installs the custom frame (keeping invisible outer side and
    /// bottom resize borders, the top inside resize edge, Aero Snap, Alt+Space and right-click
    /// window menu, and `Tx::minimize()`/`Tx::toggle_maximized()`), macOS hides its traffic
    /// lights while keeping the full-size content view and `.window_drag()` regions, and
    /// [`ChromeInsets`] reports zero `leading` and `trailing` insets. Use this when the app
    /// draws both its own titlebar and its own window controls.
    pub const fn controls(mut self, shown: bool) -> Self {
        self.controls = shown;
        self
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    /// Where [`Self::traffic_lights`] put the close button, if it did.
    pub fn traffic_lights_origin(&self) -> Option<(f32, f32)> {
        self.traffic_lights
    }

    /// Linux: draw Rune's own window frame on X11 and on Wayland compositors that offer
    /// server-side decorations (KDE, Sway, Hyprland, niri), instead of keeping the native title
    /// bar. Defaults to `false`.
    ///
    /// When `true`, the window opens without native decorations and gets the frame Rune draws on
    /// GNOME Wayland: caption buttons from the desktop's button layout (hidden when
    /// [`Self::controls`] is `false` or in full screen), interior resize bands along free edges,
    /// `.window_drag()` regions (move, double-click maximize, right-click window menu), and
    /// non-zero [`ChromeInsets`].
    ///
    /// Decorations are chosen when the window is created (`App::titlebar` /
    /// `WindowSpec::titlebar`); changing this flag later through `Cx::set_titlebar` does not
    /// move an open window between native and Rune-drawn frames. Ignored on macOS and Windows,
    /// where a titlebar always replaces the native frame, and on borderless windows.
    /// `RUNE_LINUX_FRAME=0` keeps the native frame regardless of this setting.
    pub const fn own_frame(mut self, own_frame: bool) -> Self {
        self.own_frame = own_frame;
        self
    }

    /// Whether the window shows its own caption controls over the titlebar (`true` by default).
    pub const fn has_controls(&self) -> bool {
        self.controls
    }

    /// Whether the window asks for Rune's own frame on Linux X11 and server-decorating Wayland
    /// compositors (`false` by default).
    pub const fn has_own_frame(&self) -> bool {
        self.own_frame
    }

    /// The frame macOS draws for this titlebar over `chrome`: full-size content, drag regions
    /// only, and the traffic lights where this titlebar or the app placed them, else in the
    /// band's middle (`None` when [`Self::controls`] is `false`).
    #[doc(hidden)] pub fn mac_chrome(&self, chrome: Chrome) -> Chrome {
        if !self.controls {
            return Chrome { full_size_content: true, drag_regions: true, traffic_lights: None };
        }
        let y = ((self.height - Chrome::TRAFFIC_LIGHT) / 2.0).max(0.0).round();
        let lights = self.traffic_lights.or(chrome.traffic_lights).or(Some((16.0, y)));
        Chrome { full_size_content: true, drag_regions: true, traffic_lights: lights }
    }
}

/// What the view set of the window's titlebar on its last run: `Cx::set_titlebar`, then
/// `Cx::titlebar_height` over it. Empty keeps `App::titlebar`'s.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct TitlebarSet {
    pub titlebar: Option<Titlebar>,
    pub height: Option<f32>,
}

impl TitlebarSet {
    /// The titlebar the window draws in place of the app's `base`. Keeps `base.own_frame`,
    /// since Linux decorations are chosen when the window is created.
    #[doc(hidden)] pub fn over(self, base: Titlebar) -> Titlebar {
        let titlebar = self.titlebar.map_or(base, |titlebar| Titlebar { own_frame: base.own_frame, ..titlebar });
        self.height.map_or(titlebar, |height| Titlebar { height, ..titlebar })
    }

    /// Whether the window draws another titlebar for this set than it did for `before`, over
    /// the app's `base`. A view that sets the titlebar the window opened with changes nothing,
    /// and without `App::titlebar` nothing the view sets applies.
    #[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
    #[doc(hidden)] pub fn changes(self, before: TitlebarSet, base: Option<Titlebar>) -> bool {
        base.is_some_and(|base| self.over(base) != before.over(base))
    }
}


/// What the window's own controls take of the app's titlebar, in points
/// (`Cx::chrome_insets`). The view re-runs when it changes: entering or leaving full screen,
/// revealing or hiding the macOS full-screen menu bar and titlebar, a scale change,
/// `Cx::titlebar_height`, `Cx::set_titlebar`. Memos rebuild with it too, so a `memo` closure
/// that reads it needs nothing in its version.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct ChromeInsets {
    /// From the window's left edge to the end of the controls there: the macOS traffic lights
    /// (`Cx::titlebar_inset`), or the Windows caption buttons when the app's language reads right
    /// to left (`labels::set_direction`), where the traffic lights move to the right instead, or a
    /// Linux frame's buttons when the desktop's layout puts them on the left. 0 in full
    /// screen and elsewhere.
    pub leading: f32,
    /// From the window's right edge to the start of the controls there: the Windows caption
    /// buttons, unless they're mirrored to the left, a Linux frame's buttons, or the macOS
    /// traffic lights in a right-to-left app. 0 in full screen and elsewhere.
    pub trailing: f32,
    /// The titlebar's height as the window draws it: [`Titlebar::height`] where Rune replaced
    /// the native titlebar, 0 where the native frame stays (no `App::titlebar`, a borderless
    /// window, or X11 and server-decorating Wayland compositors without [`Titlebar::own_frame`]).
    pub height: f32,
    /// Height in points that the revealed macOS full-screen menu bar and titlebar cover at the
    /// top of the window's content (`Cx::full_screen_top_inset`): 0 while hidden, outside full
    /// screen, or on other platforms.
    pub top: f32,
}

impl ChromeInsets {
    #[doc(hidden)] pub fn new(leading: f32, trailing: f32, height: f32) -> Self {
        Self { leading, trailing, height, top: 0.0 }
    }

    /// Returns a copy with [`Self::top`] set to `top` (negative and non-finite values clamp to
    /// `0.0`).
    pub fn with_top(mut self, top: f32) -> Self {
        self.top = if top.is_finite() { top.max(0.0) } else { 0.0 };
        self
    }

    /// The insets, in window points, in the points of a view zoomed `k` times (`Cx::zoom`).
    #[doc(hidden)] pub fn zoomed(self, k: f32) -> Self {
        Self {
            leading: self.leading / k,
            trailing: self.trailing / k,
            height: self.height / k,
            top: self.top / k,
        }
    }

    /// The bits a memo scope hashes, so memos rebuild when the insets change.
    #[doc(hidden)] pub fn bits(&self) -> [u32; 4] {
        [self.leading, self.trailing, self.height, self.top].map(f32::to_bits)
    }
}
