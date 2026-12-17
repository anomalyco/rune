//! Keeps a Win32 window's content (client) area at a requested aspect ratio during user
//! edge/corner drags via `RuneWndProc`'s native `WM_SIZING` handler.
//!
//! Geometry adjustment delegates directly to `rune-window`'s production
//! `adjust_win32_aspect_sizing_rect` (compiled on every host target for cross-platform tests).

#![forbid(unsafe_code)]

/// Which edge or corner of the window is being dragged in `WM_SIZING` (`WMSZ_*`).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SizingEdge {
    Left = 1,
    Right = 2,
    Top = 3,
    TopLeft = 4,
    TopRight = 5,
    Bottom = 6,
    BottomLeft = 7,
    BottomRight = 8,
}

#[cfg(any(test, feature = "test-hooks"))]
impl SizingEdge {
    /// Decodes Win32's `WMSZ_*` `wParam` value (1..=8) into a [`SizingEdge`].
    #[doc(hidden)] pub const fn from_wmsz(wparam: u32) -> Option<Self> {
        match wparam {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Top),
            4 => Some(Self::TopLeft),
            5 => Some(Self::TopRight),
            6 => Some(Self::Bottom),
            7 => Some(Self::BottomLeft),
            8 => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Delegates to `rune-window`'s production `WM_SIZING` content aspect-ratio projection.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn adjust_sizing_rect(
    rect: [i32; 4],
    edge: SizingEdge,
    chrome: (i32, i32),
    ratio: (f32, f32),
    min_content: Option<(i32, i32)>,
    max_content: Option<(i32, i32)>,
) -> [i32; 4] {
    winit::platform::windows::adjust_win32_aspect_sizing_rect(
        rect,
        edge as u32,
        chrome,
        ratio,
        min_content,
        max_content,
    )
}

/// Validates whether a `WM_SIZING` message has an active ratio, valid edge, non-null rect, and is
/// not maximized.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn sizing_target(
    ratio: Option<(f32, f32)>,
    wmsz: usize,
    lparam: isize,
    is_zoomed: impl FnOnce() -> bool,
) -> Option<(SizingEdge, (f32, f32))> {
    let ratio = ratio?;
    let edge = SizingEdge::from_wmsz(u32::try_from(wmsz).ok()?)?;
    (lparam != 0 && !is_zoomed()).then_some((edge, ratio))
}

#[cfg(target_os = "windows")]
mod native {
    use winit::platform::windows::{WindowExtWindows, set_hwnd_content_aspect_ratio};

    /// Per-window RAII guard keeping `RuneWndProc`'s native `WM_SIZING` content aspect ratio
    /// active until cleared or dropped.
    #[doc(hidden)] pub struct AspectRatio {
        hwnd: isize,
    }

    impl AspectRatio {
        /// Activates native `WM_SIZING` aspect-ratio clamping on `window` with initial `ratio`.
        #[doc(hidden)] pub fn install(window: &winit::window::Window, ratio: (f32, f32)) -> Option<Self> {
            let hwnd = window.win32_hwnd()?;
            window.set_content_aspect_ratio(Some(ratio));
            Some(Self { hwnd })
        }

        /// Updates or clears the active content aspect ratio.
        #[doc(hidden)] pub fn set(&self, ratio: Option<(f32, f32)>) {
            let _ = set_hwnd_content_aspect_ratio(self.hwnd, ratio);
        }
    }

    impl Drop for AspectRatio {
        fn drop(&mut self) {
            let _ = set_hwnd_content_aspect_ratio(self.hwnd, None);
        }
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use native::AspectRatio;
