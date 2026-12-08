//! Ambient and unfocused window frame-pacing option builders on [`App`].

use super::*;

impl<S: 'static> App<S> {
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
    /// at `fps`, and when motion ends macOS coasts for ~150 ms and stops with zero idle draws.
    ///
    /// **Interaction with other caps.** When multiple caps apply, the lower rate (longer frame
    /// period) wins: macOS Low Power Mode (60 Hz on built-in ProMotion panels) always bounds both
    /// steered and ambient frames, and combining this with `App::reveal_fps` lets reveal-only
    /// tails wake on their timer at `reveal_fps` while any concurrent unsteered animation (such as
    /// timeline growth or scroll following a stream) paces at `ambient_fps`.
    ///
    /// Enforced on macOS (`DisplayLink`), Windows, and Linux/BSD windows (`ControlFlow::WaitUntil`
    /// redraw pacing); web, overlays, mobile, and headless runs ignore it.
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
    /// minimized windows still stop drawing completely). Losing focus drops any prior steered
    /// window immediately so this cap applies on the next frame; regaining focus or sending live
    /// input over the unfocused window (such as scrolling) wakes immediately. Composes
    /// monotonically with `ambient_fps`, macOS Low Power Mode, and thermal pressure (lowest rate
    /// wins). Enforced on macOS (`DisplayLink`), Windows, and Linux/BSD windows; web, overlays,
    /// mobile, and headless runs ignore it.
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
}
