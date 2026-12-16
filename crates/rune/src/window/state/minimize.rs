//! A minimize the app asked for: one state, and one step saying when a shell carries it out.

#[cfg(test)]
use crate::runtime::Runtime;
#[cfg(not(target_arch = "wasm32"))]
use crate::runtime::RuntimeCore;

pub(crate) use rune_el::runtime_pods::minimize::{Minimize, MinimizeEvent};
#[cfg(test)]
pub(crate) use rune_el::runtime_pods::minimize::{MinimizeEffect, step};

/// A hidden poll's ask held across its own shell, without the window or event loop the shell
/// runs in: `Host` steps it around the shell, and a test drives exactly the same steps.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct HiddenPoll {
    /// The poll runs in a turn that shows the window, so it holds the ask across its shell.
    shows: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl HiddenPoll {
    pub(crate) fn new(shows: bool) -> Self { Self { shows } }

    /// Before its shell: the ask is out of the shell's hands; only an ask that arrives during
    /// the shell (a pop-up's callback) is in them.
    #[cfg(test)]
    pub(crate) fn enter<S: 'static>(&self, rt: &mut Runtime<S>) {
        self.enter_core(rt.core_mut());
    }

    pub(crate) fn enter_core(&self, rt: &mut RuntimeCore) {
        if self.shows { rt.minimize_step(MinimizeEvent::HeldForShow); }
    }

    /// After it: the held ask is due again, so the shell after the show takes it.
    #[cfg(test)]
    pub(crate) fn leave<S: 'static>(&self, rt: &mut Runtime<S>) {
        self.leave_core(rt.core_mut());
    }

    pub(crate) fn leave_core(&self, rt: &mut RuntimeCore) {
        if self.shows { rt.minimize_step(MinimizeEvent::Returned); }
    }
}

/// A shell step: take what waits, saying whether the window minimizes now.
#[cfg(test)]
pub(crate) fn shell_take<S: 'static>(rt: &mut Runtime<S>) -> bool {
    shell_take_core(rt.core_mut())
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn shell_take_core(rt: &mut RuntimeCore) -> bool {
    rt.minimize_step(MinimizeEvent::Taken)
}
