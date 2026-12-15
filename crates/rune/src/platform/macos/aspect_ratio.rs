//! Keeps a macOS window's content area at a requested aspect ratio during live resize.
//!
//! `RuneWindowDelegate` preserves `contentAspectRatio` natively across `windowWillStartLiveResize:`
//! and `windowDidEndLiveResize:`, so no per-window `NSNotificationCenter` observers are needed.

#![forbid(unsafe_code)]

use winit::platform::macos::WindowExtMacOS;
use winit::window::Window;

/// Zero-sized handle forwarding content aspect-ratio updates directly to `RuneWindowDelegate`.
pub(crate) struct AspectRatio(());

impl AspectRatio {
    /// Applies `initial` aspect ratio to `window` when set.
    pub(crate) fn new(window: &Window, initial: Option<(f32, f32)>) -> Self {
        let mut this = Self(());
        if initial.is_some() {
            this.set(window, initial);
        }
        this
    }

    /// Sets or clears `window`'s content aspect ratio.
    pub(crate) fn set(&mut self, window: &Window, ratio: Option<(f32, f32)>) {
        window.set_content_aspect_ratio(ratio.map(|(w, h)| (f64::from(w), f64::from(h))));
    }
}