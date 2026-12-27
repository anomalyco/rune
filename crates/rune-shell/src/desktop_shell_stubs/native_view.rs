//! Lean compile-time stubs for `crate::native_view` platform hosts when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};
    use crate::system_material::PresentFlag;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    #[doc(hidden)] pub fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[doc(hidden)] pub struct NativeViews {
        flag: Rc<Cell<PresentFlag>>,
    }

    impl NativeViews {
        #[inline(always)]
        #[doc(hidden)] pub fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
            Self { flag }
        }

        #[inline(always)]
        #[doc(hidden)] pub fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn requires_sync(&self) -> bool {
            self.flag.get().written()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn requires_quiet_sync(
            &self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            ignore_live_resize: bool,
        ) -> bool {
            if ignore_live_resize {
                self.flag.get().has_non_live_window_transaction()
            } else {
                self.flag.get().written()
            }
        }

        #[inline(always)]
        #[doc(hidden)] pub fn presents_plainly(&self) -> bool {
            !self.flag.get().written()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn update_draws(
            &mut self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            _window: &winit::window::Window,
            _surface: &rune_gpu::Surface<'_>,
        ) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn present(
            &mut self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            present: impl FnOnce(),
        ) {
            present();
        }

        #[inline(always)]
        #[doc(hidden)] pub fn present_cpu<R>(
            &mut self,
            _window: &winit::window::Window,
            _draws: &[NativeViewDraw],
            _scale: f32,
            present: impl FnOnce() -> R,
        ) -> R {
            present()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn detach_all(&mut self) {}
    }
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod windows {
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rune_win32::Win32::Foundation::HWND;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};
    use crate::platform::win32::dcomp_handover::Handover;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    #[doc(hidden)] pub fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        #[doc(hidden)] pub fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn has_active_under_visuals(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn clear_under_visuals(&mut self, _handover: Option<&Handover>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn sync(&mut self, _parent: HWND, _draws: &[NativeViewDraw]) {}

        #[inline(always)]
        #[doc(hidden)] pub fn sync_with_handover(
            &mut self,
            _parent: HWND,
            _draws: &[NativeViewDraw],
            _handover: Option<&Handover>,
            _defer_dcomp_commit: bool,
        ) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn detach_all(&mut self) {}
    }
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub mod linux {
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use winit::event_loop::OwnedDisplayHandle;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    #[doc(hidden)] pub fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline(always)]
    #[doc(hidden)] pub fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[derive(Default)]
    #[doc(hidden)] pub struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        #[doc(hidden)] pub fn set_owned_display(&mut self, _display: OwnedDisplayHandle) {}

        #[inline(always)]
        #[doc(hidden)] pub fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn on_host_focus_change(&mut self, _focused: bool) {}

        #[inline(always)]
        #[doc(hidden)] pub fn poll(&mut self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn sync(
            &mut self,
            _window: &winit::window::Window,
            _draws: &[NativeViewDraw],
            _scale: f32,
        ) {
        }

        #[inline(always)]
        #[doc(hidden)] pub fn sync_wayland(
            &mut self,
            _display: winit::raw_window_handle::WaylandDisplayHandle,
            _handle: winit::raw_window_handle::WaylandWindowHandle,
            _draws: &[NativeViewDraw],
            _scale: f32,
        ) {
        }

        #[inline(always)]
        #[doc(hidden)] pub fn after_present(&mut self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn detach_all(&mut self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn detach_destroyed(&mut self) {}
    }
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub mod ios {
    use std::rc::Rc;

    use rune_objc::AnyObject;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    #[derive(Default)]
    #[doc(hidden)] pub struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        #[doc(hidden)] pub fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_focus(&self, _parent: &AnyObject, _cmd: ResponderCommand) {}

        #[inline(always)]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn sync(
            &mut self,
            _parent: &AnyObject,
            _draws: &[NativeViewDraw],
            _scale: f32,
        ) {
        }

        #[inline(always)]
        #[doc(hidden)] pub fn detach_all(&mut self) {}
    }
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod web {
    use std::rc::Rc;

    use wasm_bindgen::JsValue;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    #[doc(hidden)] pub mod plan {
        use crate::native_view::NativeViewId;
        use crate::native_view::focus::PlatformFocusEvent;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[doc(hidden)] pub enum WebFocusSignal {
            Platform(PlatformFocusEvent),
            Blurred { view: NativeViewId },
        }

        #[inline(always)]
        #[doc(hidden)] pub fn parse_focus_event(_event: &rune_json::Value) -> Option<WebFocusSignal> {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn register_native_views() {}

    #[doc(hidden)] pub struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        #[doc(hidden)] pub fn new(_handle: JsValue) -> Self {
            Self
        }

        #[inline(always)]
        #[doc(hidden)] pub fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        #[doc(hidden)] pub fn has_pending_focus_events(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        #[doc(hidden)] pub fn sync(
            &mut self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            _doc_y_offset: f64,
            _allow_under: bool,
            _layer_size: [f64; 2],
        ) {}

        #[inline(always)]
        #[doc(hidden)] pub fn detach_all(&mut self) {}
    }
}
