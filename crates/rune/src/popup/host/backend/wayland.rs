//! Wayland popup surfaces and input serials for the host backend.

use std::rc::Rc;

use super::{BackendEvent, BackendKeyEvent, BackendOpenRequest, PopupBackend, PresentOutcome};
use crate::WindowHandle;
use crate::popup::placement::PopupPlacement;
use crate::popup::types::{PopupAnchorRect, PopupFallbackReason, PopupId, PopupInputKind};
use crate::runtime::RuntimeCore;

pub(in crate::popup::host) struct WaylandBackend {
    host_id: u64,
    display_ptr: Option<usize>,
    serial_surface: Option<(usize, u32)>,
    serial_guard: Option<crate::platform::wayland::serial::wire::SerialGuard>,
    custom_waker: Option<Rc<dyn Fn()>>,
}

impl WaylandBackend {
    pub(in crate::popup::host) fn new(host_id: u64) -> Self {
        Self {
            host_id,
            display_ptr: None,
            serial_surface: None,
            serial_guard: None,
            custom_waker: None,
        }
    }

    fn key(&self, id: PopupId) -> crate::platform::wayland::popup::wire::WirePopupKey {
        crate::platform::wayland::popup::wire::WirePopupKey {
            host_id: self.host_id,
            popup_id: id,
        }
    }

    fn effective_waker(&self, parent: Option<&WindowHandle>) -> Option<Rc<dyn Fn()>> {
        if let Some(w) = &self.custom_waker {
            return Some(Rc::clone(w));
        }
        let handle = parent?.clone();
        let waker: Rc<dyn Fn()> = Rc::new(move || handle.wake_app());
        Some(waker)
    }

    fn ensure_serial_guard(&mut self, window: &winit::window::Window) {
        let Some(ids) = crate::platform::wayland::popup::wire::window_wayland_ids(window) else {
            self.release_serial_guard();
            return;
        };
        if self.serial_surface == Some(ids) && self.serial_guard.is_some() {
            return;
        }
        self.release_serial_guard();
        if let Some(guard) = crate::platform::wayland::popup::wire::attach_serial_guard(window) {
            self.serial_guard = Some(guard);
            self.serial_surface = Some(ids);
        }
    }
}

impl PopupBackend for WaylandBackend {
    fn is_supported(&self, parent: Option<&WindowHandle>, scale_factor: f32) -> bool {
        let Some(window) = parent.and_then(WindowHandle::native_window) else {
            return false;
        };
        let Ok(display_ptr) = crate::platform::wayland::popup::wire::check_wayland_window(&window)
        else {
            return false;
        };
        crate::platform::wayland::popup::wire::is_surface_renderer_ready(display_ptr, scale_factor)
    }

    fn needs_runtime(&self) -> bool {
        true
    }

    fn attach_parent(&mut self, parent: &WindowHandle) {
        // Always release any prior window's serial guard on rebind; attach lazily only when a
        // grabbing popup is opened so idle windows never pay a blocking `wl_seat` roundtrip.
        self.release_serial_guard();
        let next_display = parent
            .native_window()
            .and_then(|w| crate::platform::wayland::popup::wire::window_wayland_ids(&w))
            .map(|(ptr, _)| ptr);
        if let Some(old_ptr) = self.display_ptr
            && Some(old_ptr) != next_display
        {
            crate::platform::wayland::popup::wire::forget_host(old_ptr, self.host_id);
            self.display_ptr = None;
        }
        if let Some(ptr) = next_display {
            self.display_ptr = Some(ptr);
            let waker = self.effective_waker(Some(parent));
            crate::platform::wayland::popup::wire::set_host_waker(ptr, self.host_id, waker);
        }
    }

    fn release_serial_guard(&mut self) {
        self.serial_guard = None;
        self.serial_surface = None;
    }

    fn set_waker(&mut self, parent: Option<&WindowHandle>, waker: Option<Rc<dyn Fn()>>) {
        self.custom_waker = waker;
        if let Some(ptr) = self.display_ptr {
            let effective = self.effective_waker(parent);
            crate::platform::wayland::popup::wire::set_host_waker(ptr, self.host_id, effective);
        }
    }

    fn peek_input_serial(
        &self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        if !crate::platform::wayland::popup::wire::has_serial_listeners() {
            return None;
        }
        let window = parent?.native_window()?;
        crate::platform::wayland::popup::wire::latest_window_press_serial(&window)
    }

    fn latest_input_serial(
        &mut self,
        parent: Option<&WindowHandle>,
    ) -> Option<(u32, u32, PopupInputKind)> {
        let window = parent?.native_window()?;
        if crate::platform::wayland::popup::wire::check_wayland_window(&window).is_err() {
            return None;
        }
        self.ensure_serial_guard(&window);
        crate::platform::wayland::popup::wire::latest_window_press_serial(&window)
    }

    fn open(
        &mut self,
        parent: Option<&WindowHandle>,
        req: BackendOpenRequest<'_>,
    ) -> Result<bool, PopupFallbackReason> {
        let handle = parent.ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let window = handle
            .native_window()
            .ok_or(PopupFallbackReason::ParentNotAvailable)?;
        let display_ptr = crate::platform::wayland::popup::wire::check_wayland_window(&window)?;
        if req.grab.is_some() {
            self.ensure_serial_guard(&window);
        }
        let waker = self.effective_waker(Some(handle));
        crate::platform::wayland::popup::wire::set_host_waker(display_ptr, self.host_id, waker);
        let grab =
            req.grab.map(
                |(seat, serial)| crate::platform::wayland::popup::wire::WireGrabRequest {
                    seat,
                    serial,
                    required: req.grab_required,
                },
            );
        let opened = crate::platform::wayland::popup::wire::open_for_window(
            self.key(req.id),
            &window,
            req.parent_popup,
            req.placement,
            req.scale_factor,
            grab,
            req.passive,
            req.shadow_insets,
        )?;
        self.display_ptr = Some(opened.display_ptr);
        Ok(opened.grab_attached)
    }

    fn commit_configured(
        &mut self,
        id: PopupId,
        serial: u32,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        crate::platform::wayland::popup::wire::commit_configured(
            ptr,
            self.key(id),
            serial,
            rect.width(),
            rect.height(),
            scale_factor,
            rt,
        )
    }

    fn present_frame(
        &mut self,
        id: PopupId,
        rect: PopupAnchorRect,
        scale_factor: f32,
        rt: Option<&mut RuntimeCore>,
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let rt = rt.ok_or(PopupFallbackReason::NoSurfaceRenderer)?;
        crate::platform::wayland::popup::wire::present_frame(
            ptr,
            self.key(id),
            rect.width(),
            rect.height(),
            scale_factor,
            rt,
        )
    }

    fn reposition(
        &mut self,
        parent: Option<&WindowHandle>,
        id: PopupId,
        placement: &PopupPlacement,
        scale_factor: f32,
        token: u32,
    ) -> Result<(), PopupFallbackReason> {
        let ptr = self.display_ptr.ok_or(PopupFallbackReason::BackendError)?;
        let geom = parent
            .and_then(WindowHandle::native_window)
            .and_then(|w| crate::platform::wayland::popup::wire::parent_window_geometry(&w));
        crate::platform::wayland::popup::wire::reposition(
            ptr,
            self.key(id),
            placement,
            scale_factor,
            token,
            geom,
        )
    }

    fn set_buffer_scale(
        &mut self,
        id: PopupId,
        scale_factor: f32,
    ) -> Result<(), PopupFallbackReason> {
        let Some(ptr) = self.display_ptr else {
            return Ok(());
        };
        crate::platform::wayland::popup::wire::set_buffer_scale(ptr, self.key(id), scale_factor)
    }

    fn is_frame_pending(&self, id: PopupId) -> bool {
        let Some(ptr) = self.display_ptr else {
            return false;
        };
        crate::platform::wayland::popup::wire::is_frame_pending(ptr, self.key(id))
    }

    fn supports_transparency(&self, id: PopupId) -> bool {
        let Some(ptr) = self.display_ptr else {
            return false;
        };
        crate::platform::wayland::popup::wire::effective_shadow_insets(ptr, self.key(id)).is_some()
    }

    fn effective_shadow_insets(&self, id: PopupId) -> f32 {
        let Some(ptr) = self.display_ptr else {
            return 0.0;
        };
        crate::platform::wayland::popup::wire::effective_shadow_insets(ptr, self.key(id))
            .unwrap_or(0.0)
    }

    fn destroy(&mut self, id: PopupId) {
        if let Some(ptr) = self.display_ptr {
            crate::platform::wayland::popup::wire::destroy_popup(ptr, self.key(id));
        }
    }

    fn drain_events(&mut self) -> Vec<BackendEvent> {
        let Some(ptr) = self.display_ptr else {
            return Vec::new();
        };
        use crate::platform::wayland::popup::wire::{WireKeyEvent, WirePopupEvent};
        crate::platform::wayland::popup::wire::drain_events(ptr, self.host_id)
            .into_iter()
            .map(|ev| match ev {
                WirePopupEvent::Configured {
                    id,
                    serial,
                    x,
                    y,
                    width,
                    height,
                } => BackendEvent::Configured {
                    id,
                    serial,
                    rect: PopupAnchorRect::new(x as f32, y as f32, width as f32, height as f32),
                },
                WirePopupEvent::Repositioned { id, token } => {
                    BackendEvent::Repositioned { id, token }
                }
                WirePopupEvent::PopupDone { id } => BackendEvent::PopupDone { id },
                WirePopupEvent::FrameReady { id } => BackendEvent::FrameReady { id },
                WirePopupEvent::PreferredScale { id, scale_factor } => {
                    BackendEvent::PreferredScale { id, scale_factor }
                }
                WirePopupEvent::PreferredFractionalScale { id, scale_factor } => {
                    BackendEvent::PreferredFractionalScale { id, scale_factor }
                }
                WirePopupEvent::PointerEnter { id, x, y } => {
                    BackendEvent::PointerEnter { id, x, y }
                }
                WirePopupEvent::PointerMotion { id, x, y } => {
                    BackendEvent::PointerMotion { id, x, y }
                }
                WirePopupEvent::PointerLeave { id } => BackendEvent::PointerLeave { id },
                WirePopupEvent::PointerCancel { id } => BackendEvent::PointerCancel { id },
                WirePopupEvent::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                } => BackendEvent::PointerButton {
                    id,
                    seat,
                    serial,
                    button,
                    pressed,
                    x,
                    y,
                },
                WirePopupEvent::PointerWheel { id, x, y, wheel } => {
                    BackendEvent::PointerWheel { id, x, y, wheel }
                }
                WirePopupEvent::OutsidePointerPress => BackendEvent::OutsidePointerPress,
                WirePopupEvent::KeyboardFocus { id, focused } => {
                    BackendEvent::KeyboardFocus { id, focused }
                }
                WirePopupEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                } => BackendEvent::KeyboardModifiers {
                    id,
                    mods,
                    modifier_state,
                },
                WirePopupEvent::KeyboardKey(key) => {
                    let WireKeyEvent {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    } = *key;
                    BackendEvent::KeyboardKey(Box::new(BackendKeyEvent {
                        id,
                        seat,
                        serial,
                        physical,
                        logical,
                        text,
                        consumed_mods,
                        logical_modifier,
                        mods,
                        modifier_state,
                        pressed,
                        repeat,
                    }))
                }
                WirePopupEvent::SeatRemoved { seat } => BackendEvent::SeatRemoved { seat },
                WirePopupEvent::DisplayLost => BackendEvent::DisplayLost,
            })
            .collect()
    }

    fn shutdown(&mut self) {
        if let Some(ptr) = self.display_ptr.take() {
            crate::platform::wayland::popup::wire::forget_host(ptr, self.host_id);
        }
        self.release_serial_guard();
        self.custom_waker = None;
    }
}
