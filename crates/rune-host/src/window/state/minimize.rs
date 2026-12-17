//! A minimize the app asked for: one state, and one step saying when a shell carries it out.

#[cfg(any(test, feature = "test-hooks"))]
use crate::runtime::Runtime;
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::RuntimeCore;

#[doc(hidden)] pub use rune_el::runtime_pods::minimize::{Minimize, MinimizeEvent};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_el::runtime_pods::minimize::{MinimizeEffect, step};

/// A hidden poll's ask held across its own shell, without the window or event loop the shell
/// runs in: `Host` steps it around the shell, and a test drives exactly the same steps.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct HiddenPoll {
    /// The poll runs in a turn that shows the window, so it holds the ask across its shell.
    shows: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl HiddenPoll {
    #[doc(hidden)] pub fn new(shows: bool) -> Self { Self { shows } }

    /// Before its shell: the ask is out of the shell's hands; only an ask that arrives during
    /// the shell (a pop-up's callback) is in them.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn enter<S: 'static>(&self, rt: &mut Runtime<S>) {
        self.enter_core(rt.core_mut());
    }

    #[doc(hidden)] pub fn enter_core(&self, rt: &mut RuntimeCore) {
        if self.shows { rt.minimize_step(MinimizeEvent::HeldForShow); }
    }

    /// After it: the held ask is due again, so the shell after the show takes it.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn leave<S: 'static>(&self, rt: &mut Runtime<S>) {
        self.leave_core(rt.core_mut());
    }

    #[doc(hidden)] pub fn leave_core(&self, rt: &mut RuntimeCore) {
        if self.shows { rt.minimize_step(MinimizeEvent::Returned); }
    }
}

/// A shell step: take what waits, saying whether the window minimizes now.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn shell_take<S: 'static>(rt: &mut Runtime<S>) -> bool {
    shell_take_core(rt.core_mut())
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn shell_take_core(rt: &mut RuntimeCore) -> bool {
    rt.minimize_step(MinimizeEvent::Taken)
}
