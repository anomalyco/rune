//! [`Chrome`]: window frame options (macOS full-size content, traffic lights and drag regions).

/// Window frame options. Elements marked `.window_drag()` move the window on every platform;
/// a double press there zooms (macOS follows System Settings' titlebar double-click action;
/// elsewhere it toggles maximised).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chrome {
    /// macOS: the content view fills the window under a transparent, title-less titlebar (the
    /// app draws its own titlebar area). Off: a standard titled window. Other platforms keep
    /// their native frame either way.
    pub full_size_content: bool,
    /// macOS: the close button's top-left, in points from the window's top-left, kept there
    /// across resizes and full screen (Electron's `trafficLightPosition`). `None` leaves
    /// AppKit's placement. The three buttons keep AppKit's own size and spacing.
    pub traffic_lights: Option<(f32, f32)>,
    /// macOS: only `.window_drag()` regions move the window, so content under a full-size
    /// titlebar stays clickable (Electron's app regions). Off: AppKit's titlebar band drags too.
    /// Applies only to this window's content view when borderless or full-size-content.
    /// Ordinary titled windows and NSPanel overlays keep their native behaviour.
    pub drag_regions: bool,
}

impl Chrome {
    pub const DEFAULT: Chrome = Chrome { full_size_content: true, traffic_lights: None, drag_regions: false };
    /// Headless `--chrome` overlay and checks: macOS 26 draws 14 pt buttons on a 23 pt pitch.
    pub const TRAFFIC_LIGHT: f32 = 14.0;
    pub const TRAFFIC_PITCH: f32 = 23.0;

    /// Where macOS will draw the three buttons (x, y, w, h in points), assuming macOS 26 metrics
    /// and AppKit's default origin (7, 6) when unpositioned.
    pub fn traffic_light_rects(&self) -> Option<[[f32; 4]; 3]> {
        self.traffic_light_rects_in(0.0, false)
    }

    /// Where macOS will draw the three buttons (x, y, w, h in points) inside a window `width`
    /// points wide; right to left mirrors them to the right edge with Close outermost, matching
    /// native macOS placement and [`Chrome::titlebar_inset`].
    #[doc(hidden)] pub fn traffic_light_rects_in(&self, width: f32, rtl: bool) -> Option<[[f32; 4]; 3]> {
        if !self.full_size_content && self.traffic_lights.is_none() {
            return None;
        }
        let (x, y) = self.traffic_lights.unwrap_or((7.0, 6.0));
        Some(std::array::from_fn(|i| {
            let at = x + i as f32 * Self::TRAFFIC_PITCH;
            let left = if rtl { width - at - Self::TRAFFIC_LIGHT } else { at };
            [left, y, Self::TRAFFIC_LIGHT, Self::TRAFFIC_LIGHT]
        }))
    }

    /// The trailing edge of [`Chrome::traffic_light_rects`]' zoom button, or 0 without them:
    /// what [`Cx::titlebar_inset`](crate::Cx::titlebar_inset) reports in a headless run.
    pub fn titlebar_inset(&self) -> f32 {
        self.traffic_light_rects().map_or(0.0, |r| r[2][0] + r[2][2])
    }
}

impl Default for Chrome {
    fn default() -> Self {
        Chrome::DEFAULT
    }
}
