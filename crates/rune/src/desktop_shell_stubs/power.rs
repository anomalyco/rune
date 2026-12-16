//! Lean compile-time stub for `crate::power` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PowerEvent {
    WillSleep,
    DidWake { user: bool },
    ScreenLocked,
    ScreenUnlocked,
    SessionActive,
    SessionInactive,
}

#[inline(always)]
pub fn system_idle_time() -> Option<Duration> {
    None
}

pub(crate) type OnPower<S> = fn(&mut S, PowerEvent, &mut crate::Tx);

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
pub(crate) struct PowerWatch;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl PowerWatch {
    #[inline(always)]
    pub(crate) fn sync(
        &mut self,
        _hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        _proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
    }

    #[inline(always)]
    pub(crate) fn shutdown(&mut self) {}
}
