use super::{DEFAULT, LinuxDisplay, resolve_linux_scale};

/// Lock-free tracker for the active Linux display backend and whether X11 `Xft/DPI` / `Xft.dpi`
/// is currently folded into `winit`'s `window.scale_factor()`.
#[doc(hidden)] pub struct LinuxDisplayState {
    display: std::sync::atomic::AtomicU8,
    xft_dpi: std::sync::atomic::AtomicU8,
}

impl LinuxDisplayState {
    const DISPLAY_UNKNOWN: u8 = 0;
    const DISPLAY_WAYLAND: u8 = 1;
    const DISPLAY_X11: u8 = 2;

    const XFT_UNKNOWN: u8 = 0;
    const XFT_ABSENT: u8 = 1;
    const XFT_ACTIVE: u8 = 2;

    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            display: std::sync::atomic::AtomicU8::new(Self::DISPLAY_UNKNOWN),
            xft_dpi: std::sync::atomic::AtomicU8::new(Self::XFT_UNKNOWN),
        }
    }

    #[doc(hidden)] pub fn display(&self) -> LinuxDisplay {
        match self.display.load(std::sync::atomic::Ordering::Acquire) {
            Self::DISPLAY_WAYLAND => LinuxDisplay::Wayland,
            Self::DISPLAY_X11 => LinuxDisplay::X11,
            _ => LinuxDisplay::Unknown,
        }
    }

    #[doc(hidden)] pub fn set_display(
        &self,
        wayland: bool,
        left_to_app: bool,
        winit_scale_override: bool,
        read_xft_dpi: impl FnOnce() -> Option<f64>,
    ) {
        use std::sync::atomic::Ordering;
        if wayland {
            self.xft_dpi.store(Self::XFT_ABSENT, Ordering::Release);
            self.display.store(Self::DISPLAY_WAYLAND, Ordering::Release);
        } else {
            self.xft_dpi.store(Self::XFT_UNKNOWN, Ordering::Release);
            self.display.store(Self::DISPLAY_X11, Ordering::Release);
            if !left_to_app {
                self.refresh_x11_dpi(winit_scale_override, read_xft_dpi);
            }
        }
    }

    #[doc(hidden)] pub fn refresh_x11_dpi(
        &self,
        winit_scale_override: bool,
        read_xft_dpi: impl FnOnce() -> Option<f64>,
    ) {
        use std::sync::atomic::Ordering;
        if self.display() != LinuxDisplay::X11 || winit_scale_override {
            self.xft_dpi.store(Self::XFT_ABSENT, Ordering::Release);
            return;
        }
        let active = read_xft_dpi().is_some_and(|dpi| dpi.is_finite() && dpi > 0.0);
        self.xft_dpi.store(if active { Self::XFT_ACTIVE } else { Self::XFT_ABSENT }, Ordering::Release);
    }

    #[doc(hidden)] pub fn resolve_current(
        &self,
        left_to_app: bool,
        winit_scale_override: bool,
        read_xft_dpi: impl FnOnce() -> Option<f64>,
        read_os_scale: impl FnOnce() -> f32,
    ) -> f32 {
        use std::sync::atomic::Ordering;
        if left_to_app {
            return DEFAULT;
        }
        let disp = self.display();
        if disp == LinuxDisplay::X11 {
            if winit_scale_override {
                self.xft_dpi.store(Self::XFT_ABSENT, Ordering::Release);
            } else {
                let active = match self.xft_dpi.load(Ordering::Acquire) {
                    Self::XFT_ACTIVE => true,
                    Self::XFT_ABSENT => false,
                    _ => {
                        self.refresh_x11_dpi(false, read_xft_dpi);
                        self.xft_dpi.load(Ordering::Acquire) == Self::XFT_ACTIVE
                    }
                };
                if active {
                    return resolve_linux_scale(disp, Some(96.0), false, DEFAULT);
                }
            }
        }
        resolve_linux_scale(disp, None, winit_scale_override, read_os_scale())
    }

    #[doc(hidden)] pub fn resolve_cached(
        &self,
        left_to_app: bool,
        read_os_scale: impl FnOnce() -> f32,
    ) -> f32 {
        use std::sync::atomic::Ordering;
        if left_to_app {
            return DEFAULT;
        }
        let disp = self.display();
        if disp == LinuxDisplay::X11 && self.xft_dpi.load(Ordering::Acquire) == Self::XFT_ACTIVE {
            return resolve_linux_scale(disp, Some(96.0), false, DEFAULT);
        }
        resolve_linux_scale(disp, None, false, read_os_scale())
    }
}
