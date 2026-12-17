//! Lazy `OnceLock` shell around macOS [`NativeViewsInner`] so apps without `El::native_view`
//! never statically root AppKit `NSView` / `FirstResponderWatch` / `CATransaction` hosting code.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use rune_objc::Retained;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use rune_objc::app_kit::NSView;

use crate::system_material::PresentFlag;

use super::NativeViewsInner;
use super::super::NativeViewDraw;
use super::super::focus::{PlatformFocusEvent, ResponderCommand};

#[allow(clippy::type_complexity)]
struct NativeViewMacHooks {
    create: fn(Rc<Cell<PresentFlag>>, Option<Rc<dyn Fn()>>) -> Box<dyn Any>,
    set_wake: fn(&dyn Any, Rc<dyn Fn()>),
    schedule_focus: fn(&dyn Any, ResponderCommand),
    take_focus_events: fn(&dyn Any) -> Vec<PlatformFocusEvent>,
    has_hosted_first_responder: fn(&dyn Any) -> bool,
    schedule_reclaim_on_rune_press: fn(&dyn Any),
    requires_sync: fn(&dyn Any) -> bool,
    requires_quiet_sync: fn(&dyn Any, &[NativeViewDraw], f32, bool) -> bool,
    presents_plainly: fn(&dyn Any) -> bool,
    update_draws: fn(
        &mut dyn Any,
        &[NativeViewDraw],
        f32,
        &winit::window::Window,
        &rune_gpu::Surface<'_>,
    ) -> bool,
    present: fn(&mut dyn Any, &[NativeViewDraw], f32, &mut dyn FnMut()),
    present_cpu: fn(&mut dyn Any, &winit::window::Window, &[NativeViewDraw], f32, &mut dyn FnMut()),
    #[cfg(any(test, feature = "test-hooks"))]
    detach_all: fn(&mut dyn Any),
    drop_inner: fn(Box<dyn Any>),
}

static MAC_NATIVE_VIEW_HOOK: crate::runtime::hooks::HookSlot<NativeViewMacHooks> =
    crate::runtime::hooks::HookSlot::new();

fn create_impl(flag: Rc<Cell<PresentFlag>>, wake: Option<Rc<dyn Fn()>>) -> Box<dyn Any> {
    let inner = NativeViewsInner::new(flag);
    if let Some(wake) = wake {
        inner.set_wake(wake);
    }
    Box::new(inner)
}

fn downcast_ref(inner: &dyn Any) -> &NativeViewsInner {
    inner
        .downcast_ref::<NativeViewsInner>()
        .expect("macOS NativeViews hook state type mismatch")
}

fn downcast_mut(inner: &mut dyn Any) -> &mut NativeViewsInner {
    inner
        .downcast_mut::<NativeViewsInner>()
        .expect("macOS NativeViews hook state type mismatch")
}

fn set_wake_impl(inner: &dyn Any, wake: Rc<dyn Fn()>) {
    downcast_ref(inner).set_wake(wake);
}

fn schedule_focus_impl(inner: &dyn Any, cmd: ResponderCommand) {
    downcast_ref(inner).schedule_focus(cmd);
}

fn take_focus_events_impl(inner: &dyn Any) -> Vec<PlatformFocusEvent> {
    downcast_ref(inner).take_focus_events()
}

fn has_hosted_first_responder_impl(inner: &dyn Any) -> bool {
    downcast_ref(inner).has_hosted_first_responder()
}

fn schedule_reclaim_on_rune_press_impl(inner: &dyn Any) {
    downcast_ref(inner).schedule_reclaim_on_rune_press();
}

fn requires_sync_impl(inner: &dyn Any) -> bool {
    downcast_ref(inner).requires_sync()
}

fn requires_quiet_sync_impl(
    inner: &dyn Any,
    draws: &[NativeViewDraw],
    scale: f32,
    ignore_live_resize: bool,
) -> bool {
    downcast_ref(inner).requires_quiet_sync(draws, scale, ignore_live_resize)
}

fn presents_plainly_impl(inner: &dyn Any) -> bool {
    downcast_ref(inner).presents_plainly()
}

fn update_draws_impl(
    inner: &mut dyn Any,
    draws: &[NativeViewDraw],
    scale: f32,
    window: &winit::window::Window,
    surface: &rune_gpu::Surface<'_>,
) -> bool {
    downcast_mut(inner).update_draws(draws, scale, window, surface)
}

fn present_impl(
    inner: &mut dyn Any,
    draws: &[NativeViewDraw],
    scale: f32,
    present: &mut dyn FnMut(),
) {
    downcast_mut(inner).present(draws, scale, present);
}

fn present_cpu_impl(
    inner: &mut dyn Any,
    window: &winit::window::Window,
    draws: &[NativeViewDraw],
    scale: f32,
    present: &mut dyn FnMut(),
) {
    downcast_mut(inner).present_cpu(window, draws, scale, present);
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn detach_all_impl(inner: &mut dyn Any) {
    downcast_mut(inner).detach_all();
}

fn drop_inner_impl(boxed: Box<dyn Any>) {
    if let Ok(mut inner) = boxed.downcast::<NativeViewsInner>() {
        inner.detach_all();
    }
}

#[inline]
#[doc(hidden)] pub fn register_native_views() {
    if MAC_NATIVE_VIEW_HOOK.get().is_some() {
        return;
    }
    register_native_views_cold();
}

#[cold]
#[inline(never)]
fn register_native_views_cold() {
    MAC_NATIVE_VIEW_HOOK.register(NativeViewMacHooks {
        create: create_impl,
        set_wake: set_wake_impl,
        schedule_focus: schedule_focus_impl,
        take_focus_events: take_focus_events_impl,
        has_hosted_first_responder: has_hosted_first_responder_impl,
        schedule_reclaim_on_rune_press: schedule_reclaim_on_rune_press_impl,
        requires_sync: requires_sync_impl,
        requires_quiet_sync: requires_quiet_sync_impl,
        presents_plainly: presents_plainly_impl,
        update_draws: update_draws_impl,
        present: present_impl,
        present_cpu: present_cpu_impl,
        #[cfg(any(test, feature = "test-hooks"))]
        detach_all: detach_all_impl,
        drop_inner: drop_inner_impl,
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn native_views_hook_registered() -> bool {
    MAC_NATIVE_VIEW_HOOK.get().is_some()
}

/// Per-window macOS coordinator for hosted [`El::native_view`](crate::El::native_view) and
/// [`El::native_view_under`](crate::El::native_view_under) containers.
#[doc(hidden)] pub struct NativeViews {
    flag: Rc<Cell<PresentFlag>>,
    wake: RefCell<Option<Rc<dyn Fn()>>>,
    inner: RefCell<Option<Box<dyn Any>>>,
}

impl NativeViews {
    #[doc(hidden)] pub fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            flag,
            wake: RefCell::new(None),
            inner: RefCell::new(None),
        }
    }

    #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
        *self.wake.borrow_mut() = Some(Rc::clone(&wake));
        if let Some(inner) = self.inner.borrow().as_deref()
            && let Some(h) = MAC_NATIVE_VIEW_HOOK.get()
        {
            (h.set_wake)(inner, wake);
        }
    }

    #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
        let Some(h) = MAC_NATIVE_VIEW_HOOK.get() else {
            return;
        };
        let mut slot = self.inner.borrow_mut();
        let inner = slot.get_or_insert_with(|| {
            (h.create)(Rc::clone(&self.flag), self.wake.borrow().clone())
        });
        (h.schedule_focus)(inner.as_ref(), cmd);
    }

    #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return Vec::new();
        };
        (h.take_focus_events)(inner)
    }

    #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return false;
        };
        (h.has_hosted_first_responder)(inner)
    }

    #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return;
        };
        (h.schedule_reclaim_on_rune_press)(inner);
    }

    #[doc(hidden)] pub fn requires_sync(&self) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return self.flag.get().written();
        };
        (h.requires_sync)(inner)
    }

    #[doc(hidden)] pub fn requires_quiet_sync(
        &self,
        draws: &[NativeViewDraw],
        scale: f32,
        ignore_live_resize: bool,
    ) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return if ignore_live_resize {
                self.flag.get().has_non_live_window_transaction() || !draws.is_empty()
            } else {
                self.flag.get().written()
            };
        };
        (h.requires_quiet_sync)(inner, draws, scale, ignore_live_resize)
    }

    #[doc(hidden)] pub fn presents_plainly(&self) -> bool {
        let slot = self.inner.borrow();
        let (Some(inner), Some(h)) = (slot.as_deref(), MAC_NATIVE_VIEW_HOOK.get()) else {
            return !self.flag.get().written();
        };
        (h.presents_plainly)(inner)
    }

    #[doc(hidden)] pub fn update_draws(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        let slot = self.inner.get_mut();
        if slot.is_none() && draws.is_empty() {
            return false;
        }
        let Some(h) = MAC_NATIVE_VIEW_HOOK.get() else {
            debug_assert!(
                draws.is_empty(),
                "NativeViews::update_draws dispatched without native view hook registered"
            );
            return false;
        };
        let inner = slot.get_or_insert_with(|| {
            (h.create)(Rc::clone(&self.flag), self.wake.borrow().clone())
        });
        (h.update_draws)(inner.as_mut(), draws, scale, window, surface)
    }

    #[doc(hidden)] pub fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: impl FnOnce()) {
        let slot = self.inner.get_mut();
        if slot.is_none() && draws.is_empty() {
            return present();
        }
        let Some(h) = MAC_NATIVE_VIEW_HOOK.get() else {
            debug_assert!(
                draws.is_empty(),
                "NativeViews::present dispatched without native view hook registered"
            );
            return present();
        };
        let inner = slot.get_or_insert_with(|| {
            (h.create)(Rc::clone(&self.flag), self.wake.borrow().clone())
        });
        let mut f = Some(present);
        let mut thunk = || {
            if let Some(f) = f.take() {
                f();
            }
        };
        (h.present)(inner.as_mut(), draws, scale, &mut thunk);
    }

    #[doc(hidden)] pub fn present_cpu<R>(
        &mut self,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
        present: impl FnOnce() -> R,
    ) -> R {
        let slot = self.inner.get_mut();
        if slot.is_none() && draws.is_empty() {
            return present();
        }
        let Some(h) = MAC_NATIVE_VIEW_HOOK.get() else {
            debug_assert!(
                draws.is_empty(),
                "NativeViews::present_cpu dispatched without native view hook registered"
            );
            return present();
        };
        let inner = slot.get_or_insert_with(|| {
            (h.create)(Rc::clone(&self.flag), self.wake.borrow().clone())
        });
        let mut f = Some(present);
        let mut out = None;
        let mut thunk = || {
            if let Some(f) = f.take() {
                out = Some(f());
            }
        };
        (h.present_cpu)(inner.as_mut(), window, draws, scale, &mut thunk);
        out.expect("NativeViews::present_cpu must invoke present closure")
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn detach_all(&mut self) {
        if let Some(inner) = self.inner.get_mut().as_deref_mut()
            && let Some(h) = MAC_NATIVE_VIEW_HOOK.get()
        {
            (h.detach_all)(inner);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn flush_pending_focus(&self) {
        if let Some(inner) = self.inner.borrow().as_deref() {
            downcast_ref(inner).flush_pending_focus();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn sync_into_view(
        &mut self,
        parent: &NSView,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        register_native_views();
        let slot = self.inner.get_mut();
        let inner = slot.get_or_insert_with(|| {
            create_impl(Rc::clone(&self.flag), self.wake.borrow().clone())
        });
        downcast_mut(inner.as_mut()).sync_into_view(parent, draws, scale);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn host_view(&self) -> Option<Retained<NSView>> {
        self.inner.borrow().as_deref().and_then(|inner| downcast_ref(inner).host_view())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn under_host_view(&self) -> Option<Retained<NSView>> {
        self.inner.borrow().as_deref().and_then(|inner| downcast_ref(inner).under_host_view())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn tracked_len(&self) -> usize {
        self.inner
            .borrow()
            .as_deref()
            .map_or(0, |inner| downcast_ref(inner).tracked_len())
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.get_mut().take()
            && let Some(h) = MAC_NATIVE_VIEW_HOOK.get()
        {
            (h.drop_inner)(inner);
        }
    }
}
