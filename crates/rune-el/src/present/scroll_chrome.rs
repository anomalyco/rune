//! Declarative scroll-chrome driver boundary connecting `rune-kit` vertical native scrollbars to
//! `RuntimeCore` and `PresentBridge` without opaque `Fn(ScrollPos)` user callbacks.

#![forbid(unsafe_code)]

/// Declarative scroll-chrome driver registered on a scroll viewport via
/// [`crate::PathBind::native_scroll_chrome`].
#[doc(hidden)]
pub trait ScrollChromeDriver: 'static {
    /// Runs the canonical scrollbar follow transition during normal / fallback frames.
    fn on_normal_scroll(&self, at: crate::ScrollPos, scrolled: bool, instant: bool, now: f64);

    /// A programmatic vertical glide toward the end. Ask for the last drawn
    /// (top, height) only if taking over an unfinished thumb animation.
    fn on_return_scroll(&self, at: crate::ScrollPos, instant: bool, now: f64, _drawn: &dyn Fn() -> Option<[f32; 2]>) {
        self.on_normal_scroll(at, false, instant, now);
    }

    /// Reproject geometry only after a same-frame anchor correction. No new input,
    /// reveal, or observer event. Returns whether live geometry was published.
    fn project_kept_scroll(&self, _at: crate::ScrollPos) -> bool { false }

    /// Static vertical thumb projection metrics `(min_thumb_pt, device_pixels, clear_border_pt)`.
    fn vertical_thumb_metrics(&self, _now: f64) -> Option<(f32, f32, f32)> {
        None
    }
}
