//! The Fn (Globe) key on macOS, for `Key::Modifier`. `RuneView::flagsChanged:` records Fn
//! (`keyCode == 0x3f`) transitions directly when armed via `WindowExtMacOS::set_fn_key_tracking`,
//! eliminating per-window `NSEvent` local monitors.

#![forbid(unsafe_code)]

use winit::platform::macos::WindowExtMacOS;

#[doc(hidden)] pub struct FnKey {
    window_id: winit::window::WindowId,
}

impl FnKey {
    /// Arms Fn key transition tracking directly on `window`'s `RuneView`.
    #[doc(hidden)] pub fn new(window: &winit::window::Window) -> Option<Self> {
        window.set_fn_key_tracking(true);
        Some(Self { window_id: window.id() })
    }

    #[doc(hidden)] pub fn take(&self) -> Vec<bool> {
        winit::platform::macos::take_fn_key_transitions(self.window_id)
    }
}

impl Drop for FnKey {
    fn drop(&mut self) {
        winit::platform::macos::set_fn_key_tracking(self.window_id, false);
    }
}