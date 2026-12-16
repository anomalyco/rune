//! Lean compile-time stub for `crate::taskbar` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskbarProgress {
    #[default]
    None,
    Busy,
    Paused,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppBadge {
    Count(u32),
    Dot,
}

impl From<u32> for AppBadge {
    #[inline(always)]
    fn from(count: u32) -> Self {
        Self::Count(count)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taskbar {
    pub(crate) progress: TaskbarProgress,
    pub(crate) badge: Option<(AppBadge, String)>,
}

impl Taskbar {
    #[inline(always)]
    pub fn new() -> Self {
        Self::default()
    }
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[inline(always)]
pub(crate) fn apply_to_window(_window: &winit::window::Window, _state: Taskbar) {}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[inline(always)]
pub(crate) fn remove_window(_window: &winit::window::Window) {}

#[cfg(target_os = "linux")]
pub(crate) mod linux {
    #[inline(always)]
    pub(crate) fn register_window_app_id(_window_id: u64, _app_id: &str) {}
}

#[cfg(target_os = "windows")]
pub(crate) mod windows {
    use super::Taskbar;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(crate) enum OverlayBadgeKind {
        Dot,
        Count(u8),
    }

    impl OverlayBadgeKind {
        #[inline(always)]
        pub(crate) const fn label_utf16(self) -> Option<([u16; 2], usize)> {
            match self {
                Self::Dot => None,
                Self::Count(count) if count >= 10 => Some(([b'9' as u16, b'+' as u16], 2)),
                Self::Count(count) => Some(([b'0' as u16 + count as u16, 0], 1)),
            }
        }
    }

    #[inline(always)]
    pub(crate) fn overlay_payload(_state: &Taskbar) -> (Option<OverlayBadgeKind>, &str) {
        (None, "")
    }

    #[inline(always)]
    pub(crate) fn rasterize_badge_bgra(_size: usize, _coverage: Option<&[u8]>, _out: &mut [u8]) {}
}
