//! Lean macOS `Materials` shim when `desktop-shell` is disabled.
//!
//! Omits `NSVisualEffectView`, `NSGlassEffectView`, and `CABackdropLayer` hosting while preserving
//! `CAMetalLayer` Core Animation transaction synchronization (`PresentFlag`, launch, window move,
//! live resize with `NSWindowDidEndLiveResizeNotification` teardown, and synchronous resize).

#![allow(dead_code, unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use rune_objc::{AnyObject, Retained, msg_send, objc_bool};

use crate::system_material::{MaterialDraw, PresentFlag, live};

#[inline]
fn metal_layer(surface: &rune_gpu::Surface<'_>) -> Option<Retained<AnyObject>> {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
        unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
    })
    .flatten()
}

pub(crate) struct Materials {
    flag: Rc<Cell<PresentFlag>>,
    metal: Option<Retained<AnyObject>>,
    live_end: Option<Retained<AnyObject>>,
}

impl Materials {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            flag: Rc::default(),
            metal: None,
            live_end: None,
        }
    }

    #[inline(always)]
    pub(crate) fn present_flag(&self) -> Rc<Cell<PresentFlag>> {
        self.flag.clone()
    }

    #[inline(always)]
    pub(crate) fn native(&self) -> bool {
        false
    }

    #[inline(always)]
    pub(crate) fn requires_sync(&self) -> bool {
        self.flag.get().written()
    }

    #[inline(always)]
    pub(crate) fn presents_with_transaction(&self) -> bool {
        self.flag.get().written()
    }

    #[inline(always)]
    pub(crate) fn presents_plainly(&self) -> bool {
        !self.flag.get().written()
    }

    #[inline]
    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    #[inline]
    fn remember_metal(&mut self, surface: &rune_gpu::Surface<'_>) {
        if let Some(metal) = metal_layer(surface) {
            self.metal = Some(metal);
        }
    }

    pub(crate) fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        self.remember_metal(surface);
        if let Some(on) = self.update_flag(|f| f.moving(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    pub(crate) fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        self.remember_metal(surface);
        if let Some(on) = self.update_flag(|f| f.launch(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    pub(crate) fn set_live(
        &mut self,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
        on: bool,
    ) {
        self.remember_metal(surface);
        if on
            && self.live_end.is_none()
            && let (Some(win), Some(metal)) =
                (crate::platform::macos::ns_window(window), self.metal.as_ref())
        {
            // TODO(rune-objc): pass `rune_objc` references directly once `platform/macos.rs`
            // and `system_material/macos/live.rs` drop their `objc2` bridges.
            let raw = metal.clone().into_raw().cast::<objc2::runtime::AnyObject>();
            // SAFETY: transfers one owned `+1` retain count on `metal` to `objc2::rc::Retained`.
            let objc_metal = unsafe { objc2::rc::Retained::from_raw(raw) };
            if let Some(objc_metal) = objc_metal {
                self.live_end =
                    live::watch_live_end(&win, &objc_metal, self.flag.clone()).and_then(|token| {
                        let raw = objc2::rc::Retained::into_raw(token).cast::<AnyObject>();
                        // SAFETY: transfers the `+1` retain count of the observer token from `objc2`.
                        unsafe { Retained::from_retained(raw) }
                    });
            }
        }
        if let Some(on) = self.update_flag(|f| f.live(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    pub(crate) fn set_sync_resize(
        &mut self,
        surface: Option<&rune_gpu::Surface<'_>>,
        on: bool,
    ) {
        let Some(write) = self.update_flag(|f| f.apply_sync_resize(surface.is_some(), on)) else {
            return;
        };
        if let Some(surface) = surface {
            self.remember_metal(surface);
            crate::platform::macos::present_with_transaction(surface, write);
        } else if let Some(metal) = self.metal.as_deref() {
            // SAFETY: a live CAMetalLayer retained on the main thread.
            unsafe {
                let (): () = msg_send![metal, setPresentsWithTransaction: objc_bool(write)];
            }
        }
    }

    // TODO(rune-objc): take `&Retained<AnyObject>` once `platform::cpu_frames` migrates.
    #[inline]
    pub(crate) fn update_cpu(
        &mut self,
        _transparent: bool,
        _found: bool,
        _window: &winit::window::Window,
        _layer: &objc2::rc::Retained<objc2::runtime::AnyObject>,
    ) -> bool {
        self.metal = None;
        false
    }

    #[inline]
    pub(crate) fn update(
        &mut self,
        _transparent: bool,
        _found: bool,
        _window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        self.remember_metal(surface);
        false
    }

    #[inline]
    pub(crate) fn update_draws(
        &mut self,
        _transparent: bool,
        _draws: &[MaterialDraw],
        _scale: f32,
        _window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        self.remember_metal(surface);
        false
    }

    #[inline(always)]
    pub(crate) fn present<R>(
        &mut self,
        _draws: &[MaterialDraw],
        _scale: f32,
        present: impl FnOnce() -> R,
    ) -> R {
        present()
    }
}

impl Drop for Materials {
    fn drop(&mut self) {
        if let Some(token) = self.live_end.as_deref() {
            // TODO(rune-objc): pass `token` directly once `system_material/macos/live.rs`
            // drops its `#[cfg(not(feature = "desktop-shell"))]` `objc2` bridge.
            // SAFETY: `rune_objc::AnyObject` and `objc2::runtime::AnyObject` are both align-1
            // zero-sized opaque wrappers around `struct objc_object`.
            let objc_token = unsafe { &*ptr::from_ref(token).cast::<objc2::runtime::AnyObject>() };
            live::unwatch_live_end(objc_token);
        }
    }
}
