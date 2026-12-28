//! Linux and desktop Unix native view hosting (`El::native_view`, [`NativeView`](super::NativeView)).
//!
//! ## Lazy backing and handles
//!
//! Unlike macOS, Windows, and web, [`NativeView::new`](super::NativeView::new) on Linux does not
//! know whether the slot will be mounted in an X11 or Wayland window (or which `wl_display` /
//! X11 screen it belongs to) until the first frame presents into a live window. Consequently:
//!
//! - [`NativeView::is_supported`](super::NativeView::is_supported) returns `true` on Linux (with
//!   X11 compiled behind the `x11` feature and Wayland always available).
//! - [`NativeView::is_backed`](super::NativeView::is_backed) and
//!   [`NativeView::in_window`](super::NativeView::in_window) stay `false` until the slot is
//!   attached to a live window, and return to `false` when that window closes.
//! - [`NativeView`](super::NativeView) implements both
//!   [`HasWindowHandle`](winit::raw_window_handle::HasWindowHandle) and
//!   [`HasDisplayHandle`](winit::raw_window_handle::HasDisplayHandle), returning
//!   `Err(HandleError::Unavailable)` while unbacked and the host X11 display + child window or
//!   winit's shared `wl_display` + `wl_surface` while attached.
//!
//! ## X11 host (`x11` feature, `x11rb` + `shape`)
//!
//! Each X11-backed slot owns a two-window child pair (`clip_win` + `container_win`) parented to
//! the host top-level X11 window:
//!
//! - `clip_win` matches the visible clipped physical-pixel rect (clipping scrolled/ancestor-clipped
//!   content without resizing `container_win`), applies X SHAPE bounding/input cutouts for
//!   non-modal `occluders`, and applies an empty X SHAPE 1.1 input region for `El::inert`.
//! - `container_win` is exposed via `HasWindowHandle`, preserves full unclipped dimensions,
//!   applies X SHAPE bounding scanline bands for `radius > 0`, auto-resizes direct child windows
//!   on `CreateNotify` / `ReparentNotify` and frame updates, and reports attached children via
//!   `query_tree` (unioned with [`NativeView::set_occupied`](super::NativeView::set_occupied)).
//! - If X SHAPE bounding is unavailable while non-modal occluders intersect the slot, or X SHAPE
//!   1.1 input shaping is unavailable while `El::inert` is active, `clip_win` is hidden (unmapped)
//!   rather than drawing misclipped or clickable pixels above Rune content.
//!
//! ## Wayland host (`wl_subsurface` on `SharedGlobals`) and v1 limits
//!
//! On Wayland, each attached slot creates a `wl_surface` on winit's shared `wl_display` and maps
//! it as a synchronized `wl_subsurface` (`wl_subsurface.set_sync`) above the host window surface:
//!
//! - **Same-connection renderers only (no GTK / WebKitGTK in v1):** A raw `wl_subsurface` works
//!   for embedders that render on winit's shared `wl_display` (for example WPE WebKit, Servo,
//!   GStreamer/mpv, or EGL/Vulkan surfaces). GTK and WebKitGTK open their own private `wl_display`
//!   connection and cannot attach to a `wl_surface` on winit's display; GTK-backed web views are
//!   explicitly out of scope for raw `El::native_view` in v1.
//! - **Under-hosting (`El::native_view_under`):** On Wayland `xdg_toplevel` windows with
//!   `wl_subcompositor` and a translucent-capable surface (reported via
//!   `Cx::native_view_under_supported`), `Under` slots stack below the parent via
//!   `wl_subsurface.place_below` in back-to-front paint order, stay mapped behind non-modal
//!   occluders and modals, settle to `set_desync` after the parent commit, and carry an empty
//!   input `wl_region` so pointer/wheel input reaches Rune's parent surface. X11 and layer-shell
//!   overlays remain `Above`-only.
//! - **No conflicting `wp_viewport`:** Rune never attaches `wp_viewport` to the embedder's
//!   `wl_surface` so embedder-managed viewports never trigger protocol errors.
//! - **Hide rather than misclip:** Core `wl_subsurface` has no visual pixel clipping or cutout
//!   regions (`wl_region` only affects input, not pixels). Whenever a Wayland slot is unmounted,
//!   behind a modal, partially clipped by a scroll view/ancestor/window edge (unless the slot
//!   opted into [`NativeView::set_self_clipped`](super::NativeView::set_self_clipped), in which
//!   case Rune keeps it mapped at the visible clip origin with a clip-sized input `wl_region`
//!   while the embedder crops its own buffer or `wp_viewport`), or intersected by any non-modal
//!   occluder, Rune destroys its `wl_subsurface` (unmapping it immediately while keeping its
//!   `wl_surface` and [`NativeView::in_window`](super::NativeView::in_window) live) and sets an
//!   empty input region so no misclipped or clickable surface remains above Rune content.
//! - **Occupied bit and focus handoff boundaries:** Core Wayland provides no client API to query
//!   child subsurfaces or move `wl_keyboard` focus into a subsurface on Tab. Apps should declare
//!   content via [`NativeView::set_occupied`](super::NativeView::set_occupied) for
//!   [`NativeView::has_subviews`](super::NativeView::has_subviews). Wayland-backed hosts opt out
//!   of Rune's programmatic Tab-entry order in v1 (`Enter` focus commands are explicitly refused),
//!   while [`NativeView::tabbed_out`](super::NativeView::tabbed_out) remains wired for embedders
//!   that forward keyboard input themselves.

#[doc(hidden)] pub mod events;
#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod rounded_clip;
#[doc(hidden)] pub mod wayland_plan;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod backend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod host;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wayland;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod x11;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use self::backend::Backend;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod shell {
    use std::any::Any;
    use std::cell::RefCell;
    use std::rc::Rc;

    use winit::event_loop::OwnedDisplayHandle;
    use winit::raw_window_handle::{WaylandDisplayHandle, WaylandWindowHandle};

    use super::super::NativeViewDraw;
    use super::super::focus::{PlatformFocusEvent, ResponderCommand};
    use super::host::NativeViewsInner;

    #[allow(clippy::type_complexity)]
    struct NativeViewLinuxHooks {
        create: fn(Option<OwnedDisplayHandle>, Option<Rc<dyn Fn()>>) -> Box<dyn Any>,
        set_owned_display: fn(&mut dyn Any, OwnedDisplayHandle),
        set_wake: fn(&dyn Any, Rc<dyn Fn()>),
        schedule_focus: fn(&dyn Any, ResponderCommand),
        take_focus_events: fn(&dyn Any) -> Vec<PlatformFocusEvent>,
        has_hosted_first_responder: fn(&dyn Any) -> bool,
        schedule_reclaim_on_rune_press: fn(&dyn Any),
        on_host_focus_change: fn(&mut dyn Any, bool),
        poll: fn(&mut dyn Any),
        sync: fn(&mut dyn Any, &winit::window::Window, &[NativeViewDraw], f32),
        sync_wayland: fn(&mut dyn Any, WaylandDisplayHandle, WaylandWindowHandle, &[NativeViewDraw], f32),
        after_present: fn(&mut dyn Any),
        detach_all: fn(&mut dyn Any),
        detach_destroyed: fn(&mut dyn Any),
        drop_inner: fn(Box<dyn Any>),
    }

    static LINUX_NATIVE_VIEW_HOOK: crate::runtime::hooks::HookSlot<NativeViewLinuxHooks> =
        crate::runtime::hooks::HookSlot::new();

    fn create_impl(
        owned_display: Option<OwnedDisplayHandle>,
        wake: Option<Rc<dyn Fn()>>,
    ) -> Box<dyn Any> {
        let mut inner = NativeViewsInner::default();
        if let Some(display) = owned_display {
            inner.set_owned_display(display);
        }
        if let Some(wake) = wake {
            inner.set_wake(wake);
        }
        Box::new(inner)
    }

    fn downcast_ref(inner: &dyn Any) -> &NativeViewsInner {
        inner
            .downcast_ref::<NativeViewsInner>()
            .expect("Linux NativeViews hook state type mismatch")
    }

    fn downcast_mut(inner: &mut dyn Any) -> &mut NativeViewsInner {
        inner
            .downcast_mut::<NativeViewsInner>()
            .expect("Linux NativeViews hook state type mismatch")
    }

    fn set_owned_display_impl(inner: &mut dyn Any, display: OwnedDisplayHandle) {
        downcast_mut(inner).set_owned_display(display);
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

    fn on_host_focus_change_impl(inner: &mut dyn Any, focused: bool) {
        downcast_mut(inner).on_host_focus_change(focused);
    }

    fn poll_impl(inner: &mut dyn Any) {
        downcast_mut(inner).poll();
    }

    fn sync_impl(
        inner: &mut dyn Any,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        downcast_mut(inner).sync(window, draws, scale);
    }

    fn sync_wayland_impl(
        inner: &mut dyn Any,
        display: WaylandDisplayHandle,
        handle: WaylandWindowHandle,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        downcast_mut(inner).sync_wayland(display, handle, draws, scale);
    }

    fn after_present_impl(inner: &mut dyn Any) {
        downcast_mut(inner).after_present();
    }

    fn detach_all_impl(inner: &mut dyn Any) {
        downcast_mut(inner).detach_all();
    }

    fn detach_destroyed_impl(inner: &mut dyn Any) {
        downcast_mut(inner).detach_destroyed();
    }

    fn drop_inner_impl(boxed: Box<dyn Any>) {
        if let Ok(mut inner) = boxed.downcast::<NativeViewsInner>() {
            inner.detach_all();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn register_native_views() {
        if LINUX_NATIVE_VIEW_HOOK.get().is_some() {
            return;
        }
        register_native_views_cold();
    }

    #[cold]
    #[inline(never)]
    fn register_native_views_cold() {
        LINUX_NATIVE_VIEW_HOOK.register(NativeViewLinuxHooks {
            create: create_impl,
            set_owned_display: set_owned_display_impl,
            set_wake: set_wake_impl,
            schedule_focus: schedule_focus_impl,
            take_focus_events: take_focus_events_impl,
            has_hosted_first_responder: has_hosted_first_responder_impl,
            schedule_reclaim_on_rune_press: schedule_reclaim_on_rune_press_impl,
            on_host_focus_change: on_host_focus_change_impl,
            poll: poll_impl,
            sync: sync_impl,
            sync_wayland: sync_wayland_impl,
            after_present: after_present_impl,
            detach_all: detach_all_impl,
            detach_destroyed: detach_destroyed_impl,
            drop_inner: drop_inner_impl,
        });
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn native_views_hook_registered() -> bool {
        LINUX_NATIVE_VIEW_HOOK.get().is_some()
    }

    /// Per-window Linux coordinator for hosted [`El::native_view`](crate::El::native_view) slots,
    /// lazily initialized through [`LINUX_NATIVE_VIEW_HOOK`].
    #[derive(Default)]
    #[doc(hidden)] pub struct NativeViews {
        owned_display: RefCell<Option<OwnedDisplayHandle>>,
        wake: RefCell<Option<Rc<dyn Fn()>>>,
        inner: RefCell<Option<Box<dyn Any>>>,
    }

    impl NativeViews {
        #[doc(hidden)] pub fn set_owned_display(&mut self, display: OwnedDisplayHandle) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.set_owned_display)(inner, display);
            } else {
                *self.owned_display.get_mut() = Some(display);
            }
        }

        #[doc(hidden)] pub fn set_wake(&self, wake: Rc<dyn Fn()>) {
            *self.wake.borrow_mut() = Some(Rc::clone(&wake));
            if let Some(inner) = self.inner.borrow().as_deref()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.set_wake)(inner, wake);
            }
        }

        #[doc(hidden)] pub fn schedule_focus(&self, cmd: ResponderCommand) {
            let Some(h) = LINUX_NATIVE_VIEW_HOOK.get() else {
                return;
            };
            let mut slot = self.inner.borrow_mut();
            let inner = slot.get_or_insert_with(|| {
                (h.create)(self.owned_display.borrow_mut().take(), self.wake.borrow().clone())
            });
            (h.schedule_focus)(inner.as_ref(), cmd);
        }

        #[doc(hidden)] pub fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), LINUX_NATIVE_VIEW_HOOK.get()) else {
                return Vec::new();
            };
            (h.take_focus_events)(inner)
        }

        #[doc(hidden)] pub fn has_hosted_first_responder(&self) -> bool {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), LINUX_NATIVE_VIEW_HOOK.get()) else {
                return false;
            };
            (h.has_hosted_first_responder)(inner)
        }

        #[doc(hidden)] pub fn schedule_reclaim_on_rune_press(&self) {
            let slot = self.inner.borrow();
            let (Some(inner), Some(h)) = (slot.as_deref(), LINUX_NATIVE_VIEW_HOOK.get()) else {
                return;
            };
            (h.schedule_reclaim_on_rune_press)(inner);
        }

        #[doc(hidden)] pub fn on_host_focus_change(&mut self, focused: bool) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.on_host_focus_change)(inner, focused);
            }
        }

        #[doc(hidden)] pub fn poll(&mut self) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.poll)(inner);
            }
        }

        #[doc(hidden)] pub fn sync(
            &mut self,
            window: &winit::window::Window,
            draws: &[NativeViewDraw],
            scale: f32,
        ) {
            let slot = self.inner.get_mut();
            if slot.is_none() && draws.is_empty() {
                return;
            }
            let Some(h) = LINUX_NATIVE_VIEW_HOOK.get() else {
                debug_assert!(
                    draws.is_empty(),
                    "NativeViews::sync dispatched without native view hook registered"
                );
                return;
            };
            let inner = slot.get_or_insert_with(|| {
                (h.create)(self.owned_display.borrow_mut().take(), self.wake.borrow().clone())
            });
            (h.sync)(inner.as_mut(), window, draws, scale);
        }

        #[doc(hidden)] pub fn sync_wayland(
            &mut self,
            display: WaylandDisplayHandle,
            handle: WaylandWindowHandle,
            draws: &[NativeViewDraw],
            scale: f32,
        ) {
            let slot = self.inner.get_mut();
            if slot.is_none() && draws.is_empty() {
                return;
            }
            let Some(h) = LINUX_NATIVE_VIEW_HOOK.get() else {
                debug_assert!(
                    draws.is_empty(),
                    "NativeViews::sync_wayland dispatched without native view hook registered"
                );
                return;
            };
            let inner = slot.get_or_insert_with(|| {
                (h.create)(self.owned_display.borrow_mut().take(), self.wake.borrow().clone())
            });
            (h.sync_wayland)(inner.as_mut(), display, handle, draws, scale);
        }

        #[doc(hidden)] pub fn after_present(&mut self) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.after_present)(inner);
            }
        }

        #[doc(hidden)] pub fn detach_all(&mut self) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.detach_all)(inner);
            }
        }

        #[doc(hidden)] pub fn detach_destroyed(&mut self) {
            if let Some(inner) = self.inner.get_mut().as_deref_mut()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.detach_destroyed)(inner);
            }
        }
    }

    impl Drop for NativeViews {
        fn drop(&mut self) {
            if let Some(inner) = self.inner.get_mut().take()
                && let Some(h) = LINUX_NATIVE_VIEW_HOOK.get()
            {
                (h.drop_inner)(inner);
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use self::shell::{NativeViews, register_native_views};
#[cfg(all(
    any(test, feature = "test-hooks"),
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[doc(hidden)] pub use self::shell::native_views_hook_registered;
