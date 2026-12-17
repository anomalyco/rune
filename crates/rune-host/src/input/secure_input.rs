//! One balanced native secure-input claim per focused, visible password window.

#![allow(unsafe_code)]

#[derive(Default)]
#[doc(hidden)] pub struct SecureInput(#[doc(hidden)] pub bool);

impl SecureInput {
    #[doc(hidden)] pub fn set(&mut self, active: bool) {
        if active == self.0 { return; }
        // Tests never take the claim: it would block every other app's key events.
        #[cfg(all(target_os = "macos", not(any(test, feature = "test-hooks"))))]
        // SAFETY: Carbon secure-input FFI takes no pointers; `self.0` ensures `DisableSecureEventInput`
        // only balances a prior successful `EnableSecureEventInput`.
        unsafe {
            if active {
                self.0 = EnableSecureEventInput() == 0;
            } else {
                DisableSecureEventInput();
                self.0 = false;
            }
        }
        #[cfg(any(not(target_os = "macos"), test, feature = "test-hooks"))]
        { self.0 = active; }
    }

    /// The window gained or lost focus. Losing it releases the claim at once: an idle window
    /// builds no frame to do it. Gaining it waits for a frame that sees a focused secure field.
    #[doc(hidden)] pub fn window_focus(&mut self, focused: bool) {
        if !focused { self.set(false); }
    }
}

impl Drop for SecureInput {
    fn drop(&mut self) { self.set(false); }
}

#[cfg(all(target_os = "macos", not(any(test, feature = "test-hooks"))))]
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}
