//! Interactive software-keyboard dismissal routing on Android's [`PageStack`].

use super::PageStack;

impl PageStack {
    /// Updates whether the attached `RuneView` can drive the system keyboard interactively
    /// (Android API 30+ `WindowInsetsController.controlWindowInsetsAnimation`).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn set_interactive_keyboard_supported(&mut self, supported: bool) {
        if self.env.interactive_keyboard != supported {
            self.env.interactive_keyboard = supported;
            self.sync_top_env();
        }
    }

    /// Drains any pending interactive keyboard-dismiss command and latched `OnDrag` dismiss
    /// request from the topmost page.
    #[cfg(any(target_os = "android", test))]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn take_keyboard_dismiss(
        &mut self,
    ) -> (Option<crate::runtime::InteractiveKeyboardCommand>, bool) {
        self.top_page_mut()
            .map_or((None, false), |p| p.take_keyboard_dismiss())
    }
}
