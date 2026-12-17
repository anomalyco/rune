//! Lean compile-time stub for `crate::power` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use std::time::Duration;

pub use crate::app::PowerEvent;

#[inline(always)]
pub fn system_idle_time() -> Option<Duration> {
    None
}

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::OnPower;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct PowerWatch;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl PowerWatch {
    #[inline(always)]
    #[doc(hidden)] pub fn sync(
        &mut self,
        _hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        _proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
    }

    #[inline(always)]
    #[doc(hidden)] pub fn shutdown(&mut self) {}
}
