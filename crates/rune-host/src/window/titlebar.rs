//! A titlebar the app draws itself (`App::titlebar`), and where the window's own controls sit
//! over it (`Cx::chrome_insets`).
//!
//! The app declares how tall its titlebar is; Rune takes the native one away and keeps the
//! window's controls over the app's: AppKit's traffic lights at the leading edge on macOS, and
//! the minimize, maximize and close buttons at the trailing edge on Windows, which Rune draws
//! as elements over the view. On Linux, where the Wayland compositor draws no frame of its own
//! (GNOME), Rune draws the buttons the desktop's button layout names, and the window resizes from
//! a band inside its edges (`linux`). The app keeps clear of [`ChromeInsets`] and marks the parts
//! that move the window with `.window_drag()`; hit targets inside them keep their presses.

#[cfg(any(test, feature = "test-hooks"))]
use crate::app::Chrome;

#[doc(hidden)] pub mod caption;
#[cfg_attr(
    not(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub mod linux;

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use caption::{BORDER_KEY, SERVER_EDGES_KEY};
#[doc(hidden)] pub use caption::{
    BUTTONS_KEY, EDGES_KEY, FRAME_KEY, HEADERBAR_KEY, frame, resize_edges_frame, system_bar_height,
};

#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::runtime_pods::titlebar::{Buttons, CaptionButton, CaptionState};
#[doc(hidden)] pub use rune_el::runtime_pods::titlebar::Caption;
pub use rune_el::window::titlebar::{ChromeInsets, Titlebar};
#[doc(hidden)] pub use rune_el::window::titlebar::TitlebarSet;
