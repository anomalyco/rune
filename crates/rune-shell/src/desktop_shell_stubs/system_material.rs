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

use crate::system_material::{
    DeferredTxFlush, DeferredTxFlushEffect, DeferredTxFlushEvent, MaterialDraw, PresentFlag, live,
};

#[inline]
fn metal_layer(surface: &rune_gpu::Surface<'_>) -> Option<Retained<AnyObject>> {
    crate::gpu::with_layer(surface, |layer| {
        // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
        unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
    })
    .flatten()
}

#[doc(hidden)] pub struct Materials {
    flag: Rc<Cell<PresentFlag>>,
    metal: Option<Retained<AnyObject>>,
    live_end: Option<Retained<AnyObject>>,
    tx_flush: DeferredTxFlush,
}

impl Materials {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            flag: Rc::default(),
            metal: None,
            live_end: None,
            tx_flush: DeferredTxFlush::Idle,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn present_flag(&self) -> Rc<Cell<PresentFlag>> {
        self.flag.clone()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn native(&self) -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn requires_sync(&self) -> bool {
        self.flag.get().written()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn requires_quiet_sync(
        &self,
        _draws: &[MaterialDraw],
        _scale: f32,
        ignore_live_resize: bool,
    ) -> bool {
        if ignore_live_resize {
            self.flag.get().has_non_live_window_transaction()
        } else {
            self.flag.get().written()
        }
    }

    #[inline]
    #[doc(hidden)] pub fn note_frame_presented(
        &mut self,
        transactional: bool,
        resizing: bool,
        launch_waiting: bool,
    ) {
        let _ = self.tx_flush.step(DeferredTxFlushEvent::Presented {
            transactional,
            resizing,
            launch_waiting,
        });
    }

    #[inline]
    #[doc(hidden)] pub fn reset_tx_flush(&mut self) {
        let _ = self.tx_flush.step(DeferredTxFlushEvent::Reset);
    }

    #[inline]
    #[doc(hidden)] pub fn flush_pending_turn_transaction(&mut self) {
        if self.tx_flush.step(DeferredTxFlushEvent::TurnEnding) == Some(DeferredTxFlushEffect::Flush)
        {
            crate::platform::macos::flush_present_transaction();
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn presents_with_transaction(&self) -> bool {
        self.flag.get().written()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn presents_plainly(&self) -> bool {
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

    #[doc(hidden)] pub fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        self.remember_metal(surface);
        if let Some(on) = self.update_flag(|f| f.moving(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    #[doc(hidden)] pub fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        self.remember_metal(surface);
        if let Some(on) = self.update_flag(|f| f.launch(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    #[doc(hidden)] pub fn set_live(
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
            self.live_end = live::watch_live_end(win.as_any_object(), metal, self.flag.clone());
        }
        if let Some(on) = self.update_flag(|f| f.live(on)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    #[doc(hidden)] pub fn set_sync_resize(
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

    #[inline]
    #[doc(hidden)] pub fn update_cpu(
        &mut self,
        _transparent: bool,
        _found: bool,
        _window: &winit::window::Window,
        _layer: &Retained<AnyObject>,
    ) -> bool {
        self.metal = None;
        false
    }

    #[inline]
    #[doc(hidden)] pub fn update(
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
    #[doc(hidden)] pub fn update_draws(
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
    #[doc(hidden)] pub fn present<R>(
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
            live::unwatch_live_end(token);
        }
    }
}
