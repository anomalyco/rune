//! Lean compile-time stubs for `crate::native_view` platform hosts when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};
    use crate::system_material::PresentFlag;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    pub(crate) fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    pub(crate) struct NativeViews {
        flag: Rc<Cell<PresentFlag>>,
    }

    impl NativeViews {
        #[inline(always)]
        pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
            Self { flag }
        }

        #[inline(always)]
        pub(crate) fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        pub(crate) fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        pub(crate) fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        pub(crate) fn requires_sync(&self) -> bool {
            self.flag.get().written()
        }

        #[inline(always)]
        pub(crate) fn requires_quiet_sync(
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
        pub(crate) fn presents_plainly(&self) -> bool {
            !self.flag.get().written()
        }

        #[inline(always)]
        pub(crate) fn update_draws(
            &mut self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            _window: &winit::window::Window,
            _surface: &rune_gpu::Surface<'_>,
        ) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn present(
            &mut self,
            _draws: &[NativeViewDraw],
            _scale: f32,
            present: impl FnOnce(),
        ) {
            present();
        }

        #[inline(always)]
        pub(crate) fn present_cpu<R>(
            &mut self,
            _window: &winit::window::Window,
            _draws: &[NativeViewDraw],
            _scale: f32,
            present: impl FnOnce() -> R,
        ) -> R {
            present()
        }

        #[inline(always)]
        pub(crate) fn detach_all(&mut self) {}
    }
}

#[cfg(target_os = "windows")]
pub(crate) mod windows {
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use rune_win32::Win32::Foundation::HWND;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};
    use crate::platform::win32::dcomp_handover::Handover;

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    pub(crate) fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[derive(Default)]
    pub(crate) struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        pub(crate) fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        pub(crate) fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        pub(crate) fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        pub(crate) fn has_active_under_visuals(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn clear_under_visuals(&mut self, _handover: Option<&Handover>) {}

        #[inline(always)]
        pub(crate) fn sync(&mut self, _parent: HWND, _draws: &[NativeViewDraw]) {}

        #[inline(always)]
        pub(crate) fn sync_with_handover(
            &mut self,
            _parent: HWND,
            _draws: &[NativeViewDraw],
            _handover: Option<&Handover>,
            _defer_dcomp_commit: bool,
        ) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn detach_all(&mut self) {}
    }
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
pub(crate) mod linux {
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use winit::event_loop::OwnedDisplayHandle;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    static REGISTERED: AtomicBool = AtomicBool::new(false);

    #[inline(always)]
    pub(crate) fn register_native_views() {
        REGISTERED.store(true, Ordering::Release);
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn native_views_hook_registered() -> bool {
        REGISTERED.load(Ordering::Acquire)
    }

    #[derive(Default)]
    pub(crate) struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        pub(crate) fn set_owned_display(&mut self, _display: OwnedDisplayHandle) {}

        #[inline(always)]
        pub(crate) fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        pub(crate) fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        pub(crate) fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        pub(crate) fn on_host_focus_change(&mut self, _focused: bool) {}

        #[inline(always)]
        pub(crate) fn poll(&mut self) {}

        #[inline(always)]
        pub(crate) fn sync(
            &mut self,
            _window: &winit::window::Window,
            _draws: &[NativeViewDraw],
            _scale: f32,
        ) {
        }

        #[inline(always)]
        pub(crate) fn detach_all(&mut self) {}

        #[inline(always)]
        pub(crate) fn detach_destroyed(&mut self) {}
    }
}

#[cfg(target_os = "ios")]
pub(crate) mod ios {
    use std::rc::Rc;

    use rune_objc::AnyObject;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    #[derive(Default)]
    pub(crate) struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        pub(crate) fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        pub(crate) fn schedule_focus(&self, _parent: &AnyObject, _cmd: ResponderCommand) {}

        #[inline(always)]
        pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        pub(crate) fn sync(
            &mut self,
            _parent: &AnyObject,
            _draws: &[NativeViewDraw],
            _scale: f32,
        ) {
        }

        #[inline(always)]
        pub(crate) fn detach_all(&mut self) {}
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) mod web {
    use std::rc::Rc;

    use wasm_bindgen::JsValue;

    use crate::native_view::NativeViewDraw;
    use crate::native_view::focus::{PlatformFocusEvent, ResponderCommand};

    pub(crate) mod plan {
        use crate::native_view::NativeViewId;
        use crate::native_view::focus::PlatformFocusEvent;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum WebFocusSignal {
            Platform(PlatformFocusEvent),
            Blurred { view: NativeViewId },
        }

        #[inline(always)]
        pub(crate) fn parse_focus_event(_event: &serde_json::Value) -> Option<WebFocusSignal> {
            None
        }
    }

    #[inline(always)]
    pub(crate) fn register_native_views() {}

    pub(crate) struct NativeViews;

    impl NativeViews {
        #[inline(always)]
        pub(crate) fn new(_handle: JsValue) -> Self {
            Self
        }

        #[inline(always)]
        pub(crate) fn set_wake(&self, _wake: Rc<dyn Fn()>) {}

        #[inline(always)]
        pub(crate) fn schedule_focus(&self, _cmd: ResponderCommand) {}

        #[inline(always)]
        pub(crate) fn has_pending_focus_events(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            Vec::new()
        }

        #[inline(always)]
        pub(crate) fn has_hosted_first_responder(&self) -> bool {
            false
        }

        #[inline(always)]
        pub(crate) fn schedule_reclaim_on_rune_press(&self) {}

        #[inline(always)]
        pub(crate) fn sync(&mut self, _draws: &[NativeViewDraw], _scale: f32, _doc_y_offset: f64) {}

        #[inline(always)]
        pub(crate) fn detach_all(&mut self) {}
    }
}
